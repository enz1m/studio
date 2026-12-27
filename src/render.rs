//! Draws a frame of the finished video with the graphics processor.

use crate::letters::{Letters, Words};
use crate::media::{Frame, Picture, Pool};
use crate::scene::{Backdrop, Scene, Uniforms};
use bytemuck::Zeroable as _;
use dma_texture::{Plane, Use};
use gstreamer as gst;
use iced::wgpu;
use std::collections::{HashMap, VecDeque};
use std::sync::{OnceLock, mpsc};
use wgpu::util::DeviceExt as _;

// Pixels of a pointer drawing, which covers three pointer sizes.
const ART: u32 = 384;
const ART_LEVELS: u32 = 7;

/// The one renderer behind the preview and the export.
pub struct Compositor {
    pipeline: wgpu::RenderPipeline,
    parts: Option<Parts>,
    layout: wgpu::BindGroupLayout,
    uniforms: wgpu::Buffer,
    sampler: wgpu::Sampler,
    pointers: wgpu::TextureView,
    picture: Option<Planes>,
    person: Option<Planes>,
    behind: Option<(Backdrop, [u32; 2], wgpu::TextureView)>,
    group: Option<wgpu::BindGroup>,
    plates: Plates,
    shown: Uniforms,
}

// Drawing with fewer questions for every pixel: around the picture, and in it
// when it is enlarged or made smaller.
struct Parts {
    edge: wgpu::RenderPipeline,
    sharp: wgpu::RenderPipeline,
    small: wgpu::RenderPipeline,
}

struct Planes {
    size: [u32; 2],
    fine: bool,
    luma: wgpu::Texture,
    chroma: wgpu::Texture,
    stamp: u64,
}

impl Planes {
    fn new(device: &wgpu::Device, size: [u32; 2], fine: bool) -> Self {
        let plane = |size: [u32; 2], format| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some("studio picture"),
                size: extent(size, 1),
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let color = size.map(|v| if fine { v } else { v.div_ceil(2) });
        Self {
            size,
            fine,
            luma: plane(size, wgpu::TextureFormat::R8Unorm),
            chroma: plane(color, wgpu::TextureFormat::Rg8Unorm),
            stamp: 0,
        }
    }

    fn shared(device: &wgpu::Device, picture: &Picture) -> Option<Result<Self, String>> {
        let size = [picture.width, picture.height];
        let planes = picture.video_memory()?;
        let made =
            planes.map(|plane| dma_texture::import(device, plane, Use::Read, picture.clone()));
        let [luma, chroma] = made;
        Some(luma.and_then(|luma| {
            Ok(Self {
                size,
                fine: false,
                luma,
                chroma: chroma?,
                stamp: picture.stamp,
            })
        }))
    }

    fn show(
        kept: &mut Option<Self>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        picture: &Picture,
    ) -> Result<bool, String> {
        if kept
            .as_ref()
            .is_some_and(|planes| planes.stamp == picture.stamp)
        {
            return Ok(false);
        }
        if let Some(planes) = Self::shared(device, picture) {
            *kept = Some(planes?);
            return Ok(true);
        }
        let size = [picture.width, picture.height];
        let new = kept
            .as_ref()
            .is_none_or(|planes| planes.size != size || planes.fine != picture.fine());
        if new {
            *kept = None;
        }
        let planes = kept.get_or_insert_with(|| Self::new(device, size, picture.fine()));
        planes.stamp = picture.stamp;
        let [luma, chroma] = picture.planes();
        copy(queue, &planes.luma, luma.0, luma.1, size);
        let color = [planes.chroma.width(), planes.chroma.height()];
        copy(queue, &planes.chroma, chroma.0, chroma.1, color);
        Ok(new)
    }
}

type CachedWords = (Option<([u32; 2], wgpu::BindGroup)>, u64);
struct Plates {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::BindGroup,
    // Made when the first words are shown, as reading the fonts takes a moment.
    letters: Option<Letters>,
    drawn: HashMap<Words, CachedWords>,
    frame: u64,
    corners: wgpu::Buffer,
    shown: Vec<wgpu::BindGroup>,
}

const MOST: usize = 16;

impl Plates {
    fn new(
        device: &wgpu::Device,
        module: &wgpu::ShaderModule,
        sampler: &wgpu::Sampler,
        format: wgpu::TextureFormat,
    ) -> Self {
        let layout = |ty| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("studio words"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty,
                    count: None,
                }],
            })
        };
        let sampled = layout(wgpu::BindingType::Sampler(
            wgpu::SamplerBindingType::Filtering,
        ));
        let words = layout(wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("studio words"),
            bind_group_layouts: &[Some(&sampled), Some(&words)],
            ..Default::default()
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("studio words"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some("plate_corner"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: size_of::<[f32; 5]>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32],
                })],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some("plate_paint"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            pipeline,
            sampler: device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("studio words"),
                layout: &sampled,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Sampler(sampler),
                }],
            }),
            layout: words,
            letters: None,
            drawn: HashMap::new(),
            frame: 0,
            corners: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("studio words"),
                size: (MOST * size_of::<[f32; 5]>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            shown: Vec::new(),
        }
    }

    fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, scene: &Scene) {
        self.frame += 1;
        self.shown.clear();
        let [width, height, ..] = scene.uniforms.canvas;
        let mut corners = Vec::new();
        for plate in scene.plates.iter().take(MOST) {
            let frame = self.frame;
            let drawn = self.drawn.entry(plate.words.clone()).or_insert_with(|| {
                let letters = self.letters.get_or_insert_default();
                let made = letters.draw(&plate.words).map(|map| {
                    let size = [map.width(), map.height()];
                    let view = still(device, queue, size, map.data());
                    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("studio words"),
                        layout: &self.layout,
                        entries: &[wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        }],
                    });
                    (size, group)
                });
                (made, frame)
            });
            drawn.1 = frame;
            let Some((size, group)) = &drawn.0 else {
                continue;
            };
            let [wide, high] = size.map(|side| side as f32 * plate.scale);
            let mut left = plate.at[0] - wide / 2.;
            let mut top = plate.at[1] - high * plate.above;
            // Letters that rest on whole pixels are as sharp as they were drawn.
            if plate.scale == 1. {
                (left, top) = (left.round(), top.round());
            }
            let x = |x: f32| x / width * 2. - 1.;
            let y = |y: f32| 1. - y / height * 2.;
            corners.push([
                x(left),
                y(top),
                x(left + wide),
                y(top + high),
                plate.opacity,
            ]);
            self.shown.push(group.clone());
        }
        if !corners.is_empty() {
            queue.write_buffer(&self.corners, 0, bytemuck::cast_slice(&corners));
        }
        let now = self.frame;
        self.drawn.retain(|_, (_, last)| now - *last < 90);
    }
}

fn still(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    size: [u32; 2],
    pixels: &[u8],
) -> wgpu::TextureView {
    device
        .create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("studio still"),
                size: extent(size, 1),
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            pixels,
        )
        .create_view(&wgpu::TextureViewDescriptor::default())
}

fn behind(backdrop: &Backdrop, size: [u32; 2]) -> Option<image::RgbaImage> {
    let picture = image::ImageReader::open(&backdrop.file)
        .and_then(image::ImageReader::with_guessed_format)
        .ok()?
        .decode()
        .ok()?;
    // A blurred picture has nothing to show in more pixels.
    let most = if backdrop.blur > 0. { 960 } else { 3840 };
    let less = (f64::from(most) / f64::from(size[0].max(size[1]))).min(1.);
    let size = size.map(|side| ((f64::from(side) * less) as u32).max(1));
    let filter = image::imageops::FilterType::Triangle;
    let picture = picture.resize_to_fill(size[0], size[1], filter).to_rgba8();
    Some(if backdrop.blur > 0. {
        let spread = backdrop.blur * size[0].min(size[1]) as f32 * 0.06;
        image::imageops::fast_blur(&picture, spread.max(0.5))
    } else {
        picture
    })
}

impl Compositor {
    #[must_use]
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        Self::make(device, queue, format, false)
    }

    #[must_use]
    pub fn new_offscreen(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
    ) -> Self {
        Self::make(device, queue, format, true)
    }

    fn make(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        with_parts: bool,
    ) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("studio scene"),
            source: wgpu::ShaderSource::Wgsl(include_str!("scene.wgsl").into()),
        });
        let texture = |binding, view_dimension| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("studio scene"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                texture(2, wgpu::TextureViewDimension::D2),
                texture(3, wgpu::TextureViewDimension::D2),
                texture(4, wgpu::TextureViewDimension::D2Array),
                texture(5, wgpu::TextureViewDimension::D2),
                texture(6, wgpu::TextureViewDimension::D2),
                texture(7, wgpu::TextureViewDimension::D2),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("studio scene"),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let pipeline = |constants: &[(&str, f64)]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("studio scene"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("corner"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("paint"),
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants,
                        ..Default::default()
                    },
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let parts = with_parts.then(|| Parts {
            edge: pipeline(&[("bare", 1.)]),
            sharp: pipeline(&[("bare", 1.), ("inside", 1.), ("sharpened", 1.)]),
            small: pipeline(&[("bare", 1.), ("inside", 1.)]),
        });
        let pipeline = pipeline(&[]);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        Self {
            pipeline,
            parts,
            shown: Uniforms::zeroed(),
            layout,
            uniforms: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("studio scene"),
                size: size_of::<Uniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            plates: Plates::new(device, &module, &sampler, format),
            sampler,
            pointers: pointers(device, queue),
            picture: None,
            person: None,
            behind: None,
            group: None,
        }
    }

    /// Copies what the next [`Self::draw`] needs.
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &Scene,
        picture: &Picture,
    ) -> Result<(), String> {
        let mut uniforms = scene.uniforms;
        [uniforms.view[0][3], uniforms.view[1][3]] = picture.color();
        let mut new = Planes::show(&mut self.picture, device, queue, picture)?;
        match &picture.person {
            Some(person) => new |= Planes::show(&mut self.person, device, queue, person)?,
            None => uniforms.over[1] = 0.,
        }
        let size = [0, 1].map(|axis| uniforms.canvas[axis] as u32);
        if let Some(backdrop) = &scene.backdrop {
            let kept = self.behind.as_ref();
            if kept.is_none_or(|(old, at, _)| old != backdrop || *at != size) {
                let picture = behind(backdrop, size)
                    .unwrap_or_else(|| image::RgbaImage::from_pixel(1, 1, image::Rgba([40; 4])));
                let view = still(device, queue, picture.dimensions().into(), picture.as_raw());
                self.behind = Some((backdrop.clone(), size, view));
                new = true;
            }
        }
        queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&uniforms));
        if new || self.group.is_none() {
            self.group = self.bind(device, queue);
        }
        self.plates.prepare(device, queue, scene);
        self.shown = uniforms;
        Ok(())
    }

    fn bind(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Option<wgpu::BindGroup> {
        let view =
            |texture: &wgpu::Texture| texture.create_view(&wgpu::TextureViewDescriptor::default());
        let nothing = still(device, queue, [1, 1], &[0; 4]);
        let picture = self.picture.as_ref()?;
        let [luma, chroma] = [view(&picture.luma), view(&picture.chroma)];
        let person = self.person.as_ref();
        let person = person.map(|planes| [view(&planes.luma), view(&planes.chroma)]);
        let [person_luma, person_chroma] = person.unwrap_or([nothing.clone(), nothing.clone()]);
        let behind = self.behind.as_ref().map_or(&nothing, |(.., view)| view);
        let textures = [
            &luma,
            &chroma,
            &self.pointers,
            &person_luma,
            &person_chroma,
            behind,
        ];
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: self.uniforms.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&self.sampler),
            },
        ];
        entries.extend(
            (2..)
                .zip(textures)
                .map(|(binding, view)| wgpu::BindGroupEntry {
                    binding,
                    resource: wgpu::BindingResource::TextureView(view),
                }),
        );
        Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("studio scene"),
            layout: &self.layout,
            entries: &entries,
        }))
    }

    fn passes(&self, [x, y, width, height]: [u32; 4]) -> Vec<(&wgpu::RenderPipeline, [u32; 4])> {
        let area = [x, y, x + width, y + height];
        let all = vec![(&self.pipeline, area)];
        let shown = &self.shown;
        let (Some(parts), Some(plain), Some(picture)) = (&self.parts, shown.plain(), &self.picture)
        else {
            return all;
        };
        // As in the shader, which decides alone when it is too close to call.
        let texels = picture.size[0] as f32 / (shown.frame[2] * shown.view[0][2]);
        if (texels - 1.05).abs() < 0.001
            || shown.target != [0., 0., shown.canvas[0], shown.canvas[1]]
        {
            return all;
        }
        let within = |[left, top, right, bottom]: [f32; 4]| {
            [
                (left as u32).clamp(area[0], area[2]),
                (top as u32).clamp(area[1], area[3]),
                (right as u32).clamp(area[0], area[2]),
                (bottom as u32).clamp(area[1], area[3]),
            ]
        };
        let pointed = shown.pointed().map(within);
        if pointed == Some(area) {
            return all;
        }
        let inner = within(plain);
        let inside = if texels < 1.05 {
            &parts.sharp
        } else {
            &parts.small
        };
        let [left, top, right, bottom] = inner;
        let mut passes = vec![
            (inside, inner),
            (&parts.edge, [area[0], area[1], area[2], top]),
            (&parts.edge, [area[0], bottom, area[2], area[3]]),
            (&parts.edge, [area[0], top, left, bottom]),
            (&parts.edge, [right, top, area[2], bottom]),
        ];
        passes.extend(pointed.map(|spot| (&self.pipeline, spot)));
        passes
    }

    /// Draws the prepared frame over `area` (x, y, width, height) of the target.
    pub fn draw(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        area: [u32; 4],
    ) {
        let Some(group) = &self.group else {
            return;
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("studio scene"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, group, &[]);
        for (pipeline, [left, top, right, bottom]) in self.passes(area) {
            if right > left && bottom > top {
                pass.set_scissor_rect(left, top, right - left, bottom - top);
                pass.set_pipeline(pipeline);
                pass.draw(0..3, 0..1);
            }
        }
        if self.plates.shown.is_empty() {
            return;
        }
        pass.set_scissor_rect(area[0], area[1], area[2], area[3]);
        let [x, y, width, height] = self.shown.target;
        pass.set_viewport(x, y, width, height, 0., 1.);
        pass.set_pipeline(&self.plates.pipeline);
        pass.set_bind_group(0, &self.plates.sampler, &[]);
        pass.set_vertex_buffer(0, self.plates.corners.slice(..));
        for (n, group) in (0..).zip(&self.plates.shown) {
            pass.set_bind_group(1, group, &[]);
            pass.draw(0..4, n..n + 1);
        }
    }
}

fn extent([width, height]: [u32; 2], layers: u32) -> wgpu::Extent3d {
    wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: layers,
    }
}

fn copy(queue: &wgpu::Queue, texture: &wgpu::Texture, data: &[u8], stride: u32, size: [u32; 2]) {
    queue.write_texture(
        texture.as_image_copy(),
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(stride),
            rows_per_image: None,
        },
        extent(size, 1),
    );
}

/// Draws the app's pointer SVGs once so opening the editor does not wait on them.
pub fn warm_pointers() {
    let _ = pointer_art();
}

fn pointer_art() -> &'static [u8] {
    static ART_PIXELS: OnceLock<Vec<u8>> = OnceLock::new();
    ART_PIXELS.get_or_init(|| {
        let drawings: [&[u8]; 11] = [
            include_bytes!("../assets/cursors/arrow.svg"),
            include_bytes!("../assets/cursors/hand.svg"),
            include_bytes!("../assets/cursors/text.svg"),
            include_bytes!("../assets/cursors/grab.svg"),
            include_bytes!("../assets/cursors/grabbing.svg"),
            include_bytes!("../assets/cursors/across.svg"),
            include_bytes!("../assets/cursors/upright.svg"),
            include_bytes!("../assets/cursors/falling.svg"),
            include_bytes!("../assets/cursors/rising.svg"),
            include_bytes!("../assets/cursors/cross.svg"),
            include_bytes!("../assets/cursors/barred.svg"),
        ];
        let mut pixels = Vec::new();
        for drawing in drawings {
            let tree = resvg::usvg::Tree::from_data(drawing, &resvg::usvg::Options::default())
                .expect("valid pointer drawing");
            for level in 0..ART_LEVELS {
                let side = ART >> level;
                let mut map = resvg::tiny_skia::Pixmap::new(side, side).expect("pointer size");
                let scale = side as f32 / tree.size().width();
                resvg::render(
                    &tree,
                    resvg::tiny_skia::Transform::from_scale(scale, scale),
                    &mut map.as_mut(),
                );
                pixels.extend_from_slice(map.data());
            }
        }
        pixels
    })
}

// The app's own pointer drawings at every size they may be shown in.
fn pointers(device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::TextureView {
    let pixels = pointer_art();
    device
        .create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("studio pointers"),
                size: extent([ART; 2], 11),
                mip_level_count: ART_LEVELS,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            pixels,
        )
        .create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        })
}

/// A renderer without a window, for exports and still pictures.
pub struct Offscreen {
    device: wgpu::Device,
    queue: wgpu::Queue,
    compositor: Compositor,
    target: wgpu::Texture,
    size: [u32; 2],
    stride: u32,
    split: Option<Split>,
    free: (mpsc::Sender<wgpu::Buffer>, mpsc::Receiver<wgpu::Buffer>),
    drawn: VecDeque<(Paper, wgpu::SubmissionIndex)>,
    pool: Option<Pool>,
}

enum Paper {
    Readable(wgpu::Buffer),
    Encoder(gst::Buffer),
}

/// The bytes of a drawn frame, where the graphics device wrote them.
pub struct Drawn {
    bytes: Option<wgpu::BufferView>,
    buffer: wgpu::Buffer,
    free: mpsc::Sender<wgpu::Buffer>,
}

impl AsRef<[u8]> for Drawn {
    fn as_ref(&self) -> &[u8] {
        self.bytes.as_deref().unwrap_or_default()
    }
}

impl Drop for Drawn {
    fn drop(&mut self) {
        self.bytes = None;
        self.buffer.unmap();
        // Fails once nothing more is drawn.
        let _ = self.free.send(self.buffer.clone());
    }
}

struct Split {
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    start: wgpu::Buffer,
    whole: wgpu::Buffer,
    stride: u32,
}

impl Split {
    fn new(device: &wgpu::Device, target: &wgpu::Texture, stride: u32) -> Self {
        let bytes = u64::from(stride) * u64::from(target.height()) * 3 / 2;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("studio split"),
            source: wgpu::ShaderSource::Wgsl(include_str!("split.wgsl").into()),
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty,
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("studio split"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    1,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
                entry(
                    2,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
            ],
        });
        let whole = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("studio split"),
            size: bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let start = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("studio split"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("studio split"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: whole.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: start.as_entire_binding(),
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("studio split"),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("studio split"),
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("split"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        Self {
            pipeline,
            group,
            start,
            whole,
            stride,
        }
    }

    fn give(&self, encoder: &mut wgpu::CommandEncoder, planes: &[wgpu::Texture; 2]) {
        let rows = [0, u64::from(planes[0].height())];
        for (plane, before) in planes.iter().zip(rows) {
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer: &self.whole,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: before * u64::from(self.stride),
                        bytes_per_row: Some(self.stride),
                        rows_per_image: None,
                    },
                },
                plane.as_image_copy(),
                plane.size(),
            );
        }
    }

    fn run(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, area: [u32; 4]) {
        let [left, top, right, bottom] = area;
        // Every step makes four by two pixels, and colour also depends on the
        // pixel to the left.
        let start = [left / 4, top / 2];
        let end = [right / 4 + 1, bottom.div_ceil(2)];
        queue.write_buffer(
            &self.start,
            0,
            bytemuck::cast_slice(&[start[0], start[1], self.stride / 4, 0]),
        );
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_bind_group(0, &self.group, &[]);
        pass.set_pipeline(&self.pipeline);
        let [across, down] = [0, 1].map(|axis| (end[axis] - start[axis]).div_ceil(8));
        pass.dispatch_workgroups(across, down, 1);
    }
}

impl Offscreen {
    /// Frames drawn at the same time.
    pub const AHEAD: usize = 3;

    /// # Errors
    ///
    /// Fails when no graphics device is available, not even a software one.
    pub async fn new(size: [u32; 2]) -> Result<Self, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            })
            .await
            .map_err(|error| error.to_string())?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                required_features: adapter.features()
                    & wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF,
                ..Default::default()
            })
            .await
            .map_err(|error| error.to_string())?;
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let compositor = Compositor::new_offscreen(&device, &queue, format);
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("studio frame"),
            size: extent(size, 1),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Ok(Self {
            device,
            queue,
            compositor,
            target,
            size,
            stride: (size[0] * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT),
            split: None,
            free: mpsc::channel(),
            drawn: VecDeque::new(),
            pool: None,
        })
    }

    /// The memory layouts that the graphics device can use for `wanted`.
    #[must_use]
    pub fn layouts(&self, wanted: Use) -> Vec<u64> {
        dma_texture::modifiers(&self.device, wanted)
    }

    /// Makes [`Self::finish`] return light and colour as video has them: in
    /// memory of `pool`, or a plane of the one, then a half-size plane of the
    /// other, with rows of whole four bytes.
    pub fn for_video(&mut self, pool: Option<Pool>) {
        let row = if pool.is_some() {
            wgpu::COPY_BYTES_PER_ROW_ALIGNMENT
        } else {
            4
        };
        let stride = self.size[0].next_multiple_of(row);
        self.split = Some(Split::new(&self.device, &self.target, stride));
        self.free = mpsc::channel();
        self.pool = pool;
    }

    /// Starts drawing a frame over the one before. Only `area` (left, top,
    /// right, bottom) is drawn; the rest has to look as it did.
    ///
    /// # Errors
    ///
    /// Fails when memory of the video hardware does not work as expected.
    pub fn begin(
        &mut self,
        scene: &Scene,
        picture: &Picture,
        area: [u32; 4],
    ) -> Result<(), String> {
        self.compositor
            .prepare(&self.device, &self.queue, scene, picture)?;
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let view = self
            .target
            .create_view(&wgpu::TextureViewDescriptor::default());
        let [left, top, right, bottom] = area;
        self.compositor
            .draw(&mut encoder, &view, [left, top, right - left, bottom - top]);
        let paper = match (&self.split, &self.pool) {
            (Some(split), Some(pool)) => {
                let buffer = pool.next()?;
                let plane = |n| {
                    let plane = Plane::of(&buffer, n, pool.layout, self.size)
                        .ok_or("the encoder has no video memory")?;
                    dma_texture::import(&self.device, plane, Use::Fill, ())
                };
                let planes = [plane(0)?, plane(1)?];
                split.run(&self.queue, &mut encoder, area);
                split.give(&mut encoder, &planes);
                Paper::Encoder(buffer)
            }
            (split, _) => {
                let stride = u64::from(self.stride);
                let bytes = split
                    .as_ref()
                    .map_or(stride * u64::from(self.size[1]), |split| split.whole.size());
                let buffer = self.free.1.try_recv().unwrap_or_else(|_| {
                    self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("studio frame"),
                        size: bytes,
                        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    })
                });
                if let Some(split) = split {
                    split.run(&self.queue, &mut encoder, area);
                    encoder.copy_buffer_to_buffer(&split.whole, 0, &buffer, 0, bytes);
                } else {
                    encoder.copy_texture_to_buffer(
                        self.target.as_image_copy(),
                        wgpu::TexelCopyBufferInfo {
                            buffer: &buffer,
                            layout: wgpu::TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(self.stride),
                                rows_per_image: None,
                            },
                        },
                        extent(self.size, 1),
                    );
                }
                Paper::Readable(buffer)
            }
        };
        let index = self.queue.submit([encoder.finish()]);
        if let Paper::Readable(buffer) = &paper {
            buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        }
        self.drawn.push_back((paper, index));
        Ok(())
    }

    /// The oldest frame begun, once it is drawn: RGBA in rows of whole 256
    /// bytes, or what [`Self::for_video`] says.
    ///
    /// # Errors
    ///
    /// Fails when none was begun or the graphics device stops answering.
    pub fn finish(&mut self) -> Result<Frame, String> {
        let (paper, index) = self.drawn.pop_front().ok_or("nothing is being drawn")?;
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: Some(std::time::Duration::from_secs(20)),
            })
            .map_err(|error| error.to_string())?;
        let buffer = match paper {
            Paper::Encoder(buffer) => return Ok(Frame::Ready(buffer)),
            Paper::Readable(buffer) => buffer,
        };
        let bytes = buffer
            .slice(..)
            .get_mapped_range()
            .map_err(|error| error.to_string())?;
        Ok(Frame::Drawn(Drawn {
            bytes: Some(bytes),
            buffer,
            free: self.free.0.clone(),
        }))
    }

    /// The oldest frame begun as tightly packed RGBA.
    ///
    /// # Errors
    ///
    /// Fails when [`Self::finish`] does.
    pub fn pixels(&mut self) -> Result<Vec<u8>, String> {
        let Frame::Drawn(drawn) = self.finish()? else {
            return Err("the frame is not readable".into());
        };
        let rows = drawn.as_ref().chunks_exact(self.stride as usize);
        let row = self.size[0] as usize * 4;
        Ok(rows.flat_map(|line| &line[..row]).copied().collect())
    }

    /// Draws one frame and returns its pixels as tightly packed RGBA.
    ///
    /// # Errors
    ///
    /// Fails when the graphics device stops answering.
    pub fn frame(&mut self, scene: &Scene, picture: &Picture) -> Result<Vec<u8>, String> {
        self.begin(scene, picture, [0, 0, self.size[0], self.size[1]])?;
        self.pixels()
    }
}
