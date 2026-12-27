struct Scene {
    target_box: vec4f,
    canvas: vec4f,
    frame: vec4f,
    view: array<vec4f, 2>,
    pointer: array<vec4f, 2>,
    ring: vec4f,
    options: vec4f,
    colors: array<vec4f, 3>,
    person: vec4f,
    over: vec4f,
    signs: array<vec4f, 16>,
    room: vec4f,
    rim: vec4f,
}

@group(0) @binding(0) var<uniform> scene: Scene;
@group(0) @binding(1) var smooth_sampler: sampler;
@group(0) @binding(2) var luma: texture_2d<f32>;
@group(0) @binding(3) var chroma: texture_2d<f32>;
@group(0) @binding(4) var pointers: texture_2d_array<f32>;
@group(0) @binding(5) var person_luma: texture_2d<f32>;
@group(0) @binding(6) var person_chroma: texture_2d<f32>;
@group(0) @binding(7) var behind: texture_2d<f32>;

// A processor that draws works through every branch for every pixel, so it
// gets variants without the parts that cannot show. All give the same colours.
override bare = false;
override inside = false;
override sharpened = false;

@vertex
fn corner(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    return vec4f(f32((i << 1u) & 2u) * 2. - 1., 1. - f32(i & 2u) * 2., 0., 1.);
}

fn rounded(p: vec2f, half: vec2f, radius: f32) -> f32 {
    let q = abs(p) - half + radius;
    return length(max(q, vec2f(0.))) + min(max(q.x, q.y), 0.) - radius;
}

// The share of a normal distribution on the inside of an edge.
fn soft(distance: f32, spread: f32) -> f32 {
    let x = distance / (spread * 1.414);
    let t = 1. / (1. + 0.47047 * abs(x));
    let e = 1. - t * (0.3480242 - t * (0.0958798 - 0.7478556 * t)) * exp(-x * x);
    return 0.5 - 0.5 * sign(x) * e;
}

// Catmull-Rom in nine linear reads: enlarged text keeps its edges.
fn sharp(uv: vec2f) -> f32 {
    let size = vec2f(textureDimensions(luma));
    let at = uv * size;
    let middle = floor(at - 0.5) + 0.5;
    let f = at - middle;
    let w0 = f * (-0.5 + f * (1. - 0.5 * f));
    let w1 = 1. + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2. - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let w12 = w1 + w2;
    let t0 = (middle - 1.) / size;
    let t3 = (middle + 2.) / size;
    let t12 = (middle + w2 / w12) / size;
    var sum = 0.;
    sum += textureSampleLevel(luma, smooth_sampler, vec2f(t0.x, t0.y), 0.).r * w0.x * w0.y;
    sum += textureSampleLevel(luma, smooth_sampler, vec2f(t12.x, t0.y), 0.).r * w12.x * w0.y;
    sum += textureSampleLevel(luma, smooth_sampler, vec2f(t3.x, t0.y), 0.).r * w3.x * w0.y;
    sum += textureSampleLevel(luma, smooth_sampler, vec2f(t0.x, t12.y), 0.).r * w0.x * w12.y;
    sum += textureSampleLevel(luma, smooth_sampler, vec2f(t12.x, t12.y), 0.).r * w12.x * w12.y;
    sum += textureSampleLevel(luma, smooth_sampler, vec2f(t3.x, t12.y), 0.).r * w3.x * w12.y;
    sum += textureSampleLevel(luma, smooth_sampler, vec2f(t0.x, t3.y), 0.).r * w0.x * w3.y;
    sum += textureSampleLevel(luma, smooth_sampler, vec2f(t12.x, t3.y), 0.).r * w12.x * w3.y;
    sum += textureSampleLevel(luma, smooth_sampler, vec2f(t3.x, t3.y), 0.).r * w3.x * w3.y;
    return clamp(sum, 0., 1.);
}

// The same from four times four pixels, which a processor reads faster.
fn gathered(uv: vec2f) -> f32 {
    let size = vec2f(textureDimensions(luma));
    let at = uv * size;
    let middle = floor(at - 0.5) + 0.5;
    let f = at - middle;
    let w0 = f * (-0.5 + f * (1. - 0.5 * f));
    let w1 = 1. + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2. - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let near = (middle - 0.5) / size;
    let far = (middle + 1.5) / size;
    let a = textureGather(0, luma, smooth_sampler, near);
    let b = textureGather(0, luma, smooth_sampler, vec2f(far.x, near.y));
    let c = textureGather(0, luma, smooth_sampler, vec2f(near.x, far.y));
    let d = textureGather(0, luma, smooth_sampler, far);
    let across = vec4f(w0.x, w1.x, w2.x, w3.x);
    let rows = vec4f(
        dot(vec4f(a.wz, b.wz), across),
        dot(vec4f(a.xy, b.xy), across),
        dot(vec4f(c.wz, d.wz), across),
        dot(vec4f(c.xy, d.xy), across),
    );
    return clamp(dot(rows, vec4f(w0.y, w1.y, w2.y, w3.y)), 0., 1.);
}

// `step` is one video pixel in texture coordinates.
fn picture(uv: vec2f, step: vec2f) -> vec3f {
    let texels = step.x * f32(textureDimensions(luma).x);
    var y: f32;
    if sharpened {
        y = gathered(uv);
    } else if !inside && texels <= 1.05 {
        y = sharp(uv);
    } else {
        // Averages every recorded pixel under a smaller video pixel.
        let n = i32(clamp(ceil(texels), 2., 4.));
        var sum = 0.;
        for (var j = 0; j < n; j++) {
            for (var i = 0; i < n; i++) {
                let offset = (vec2f(f32(i), f32(j)) + 0.5) / f32(n) - 0.5;
                sum += textureSampleLevel(luma, smooth_sampler, uv + offset * step, 0.).r;
            }
        }
        y = sum / f32(n * n);
    }
    // Colour shared by two pixels sits on the left one.
    let wide = f32(textureDimensions(chroma).x);
    let aside = select(0., 0.25 / wide, wide < f32(textureDimensions(luma).x));
    return colored(y, textureSampleLevel(chroma, smooth_sampler, uv + vec2f(aside, 0.), 0.).rg);
}

fn colored(y: f32, both: vec2f) -> vec3f {
    return convert(y,both,scene.view[0].w,scene.view[1].w);
}

fn convert(y:f32,both:vec2f,matrix:f32,full:f32)->vec3f {
    let c = both - 128. / 255.;
    let l = select((y - 16. / 255.) * 255. / 219.,y,full>0.);
    let k = select(c * 255. / 224.,c,full>0.);
    if matrix==1. {
        return clamp(vec3f(l+1.402*k.y,l-0.344136*k.x-0.714136*k.y,l+1.772*k.x),vec3f(0.),vec3f(1.));
    }
    if matrix==2. {
        return clamp(vec3f(l+1.4746*k.y,l-0.16455*k.x-0.57135*k.y,l+1.8814*k.x),vec3f(0.),vec3f(1.));
    }
    return clamp(vec3f(
        l + 1.5748 * k.y,
        l - 0.1873 * k.x - 0.4681 * k.y,
        l + 1.8556 * k.x,
    ), vec3f(0.), vec3f(1.));
}

/// The same picture as `waves` in looks.rs.
fn waves(t: f32, across: f32, reach: f32) -> vec3f {
    var color = scene.colors[0].rgb * (1. - 0.12 * t);
    for (var i = 1; i < 6; i++) {
        let n = f32(i);
        let edge = 0.17 * n - 0.03 + 0.07 * sin(across * 4.2 + n * 1.9) + 0.025 * sin(across * 9. - n * 2.6);
        let past = t - edge;
        let level = n / 5. * 2.;
        let low = mix(scene.colors[0].rgb, scene.colors[1].rgb, min(level, 1.));
        let layer = mix(low, scene.colors[2].rgb, max(level - 1., 0.)) * (1.06 - 0.35 * max(past, 0.));
        color *= 1. - 0.22 * exp(min(past, 0.) * 22.);
        color = mix(color, layer, clamp(past * reach * 0.8 + 0.5, 0., 1.));
    }
    return min(color, vec3f(1.));
}

fn backdrop(p: vec2f) -> vec3f {
    if scene.options.y < 0.5 {
        return vec3f(0.);
    }
    let size = scene.canvas.xy;
    if scene.options.y > 2.5 {
        return textureSampleLevel(behind, smooth_sampler, p / size, 0.).rgb;
    }
    let angle = scene.options.z;
    let along = vec2f(cos(angle), sin(angle));
    let reach = abs(along.x) * size.x + abs(along.y) * size.y;
    let t = clamp(dot(p - size / 2., along) / reach + 0.5, 0., 1.);
    if scene.options.y > 1.5 {
        return waves(t, dot(p - size / 2., vec2f(-along.y, along.x)) / reach, reach);
    }
    let first = mix(scene.colors[0].rgb, scene.colors[1].rgb, smoothstep(0., 0.55, t));
    return mix(first, scene.colors[2].rgb, smoothstep(0.45, 1., t));
}

// Averages so much together that nothing in it can be read.
fn hidden(q: vec2f, corner: vec2f) -> vec3f {
    let cell = 0.026 * min(scene.canvas.x, scene.canvas.y);
    let at = (q - corner) / cell - 0.5;
    let near = floor(at);
    let part = smoothstep(vec2f(0.), vec2f(1.), at - near);
    var y = 0.;
    var both = vec2f(0.);
    for (var n = 0; n < 4; n++) {
        let which = vec2f(f32(n & 1), f32(n >> 1));
        let weights = mix(1. - part, part, which);
        let middle = corner + (near + which) * cell;
        var light = 0.;
        var color = vec2f(0.);
        for (var i = 0; i < 25; i++) {
            let spot = middle + (vec2f(f32(i % 5), f32(i / 5)) + 0.5) / 5. * cell;
            let uv = clamp((spot - scene.frame.xy) / scene.frame.zw, vec2f(0.), vec2f(1.));
            light += textureSampleLevel(luma, smooth_sampler, uv, 0.).r;
            color += textureSampleLevel(chroma, smooth_sampler, uv, 0.).rg;
        }
        y += light / 25. * weights.x * weights.y;
        both += color / 25. * weights.x * weights.y;
    }
    return colored(y, both);
}

fn stroke(q: vec2f, tail: vec2f, to: vec2f) -> f32 {
    let along = to - tail;
    let part = clamp(dot(q - tail, along) / max(dot(along, along), 0.0001), 0., 1.);
    return length(q - tail - along * part);
}

fn boxed(q: vec2f, area: vec4f) -> f32 {
    let half = (area.zw - area.xy) / 2.;
    let radius = min(0.012 * min(scene.canvas.x, scene.canvas.y), min(half.x, half.y));
    return rounded(q - area.xy - half, half, radius);
}

// Lights up some places and draws arrows.
fn marked(under: vec3f, q: vec2f, zoom: f32) -> vec3f {
    let unit = min(scene.canvas.x, scene.canvas.y) / 1000.;
    var color = under;
    var dark = 0.;
    var lit = 0.;
    for (var i = 0; i < 16; i += 2) {
        let how = scene.signs[i + 1];
        if how.x == 0. {
            break;
        }
        if how.x == 2. {
            dark = max(dark, how.y);
            lit = max(lit, clamp(0.5 - boxed(q, scene.signs[i]) * zoom, 0., 1.) * how.y);
        }
    }
    color *= 1. - 0.62 * max(dark - lit, 0.);
    for (var i = 0; i < 16; i += 2) {
        let how = scene.signs[i + 1];
        if how.x == 0. {
            break;
        }
        if how.x != 1. {
            continue;
        }
        let tail = scene.signs[i].xy;
        let whole = scene.signs[i].zw - tail;
        let along = whole / max(length(whole), 0.001);
        let tip = tail + whole * how.z;
        let head = min(30. * unit, length(whole) * 0.45);
        let aside = vec2f(-along.y, along.x);
        let shaft = stroke(q, tail, tip);
        let left = stroke(q, tip, tip - (along * 0.8 + aside * 0.62) * head);
        let right = stroke(q, tip, tip - (along * 0.8 - aside * 0.62) * head);
        let far = min(shaft, min(left, right)) - 5.2 * unit;
        color *= 1. - 0.4 * soft(far - 2. * unit, 6. * unit) * how.y;
        color = mix(color, vec3f(1.), clamp(0.5 - (far - 2.6 * unit) * zoom, 0., 1.) * how.y);
        color = mix(color, vec3f(0.98, 0.29, 0.24), clamp(0.5 - far * zoom, 0., 1.) * how.y);
    }
    return color;
}

// The recorded picture with its rim: left, top, width and height.
fn outer() -> vec4f {
    let rim = scene.rim;
    return scene.frame + vec4f(-rim.x, -rim.y, 2. * rim.x, rim.x + rim.y);
}

// The edge of a device, `edge` away from its outline.
fn rimmed(edge: f32, zoom: f32) -> vec3f {
    let bar = scene.rim.y;
    let metal = clamp(0.5 + (edge + bar * 0.1) * zoom, 0., 1.);
    return mix(vec3f(0.035, 0.036, 0.04), vec3f(0.36, 0.37, 0.39), metal);
}

// The picture in front of the background. `p` is in the video, `q` before zooming.
fn ground(p: vec2f, q: vec2f, zoom: f32) -> vec3f {
    if inside {
        return picture((q - scene.frame.xy) / scene.frame.zw, 1. / (scene.frame.zw * zoom));
    }
    // What is seen of it, before zooming.
    let whole = outer();
    let low = max(whole.xy, q + (scene.room.xy - p) / zoom);
    let high = min(whole.xy + whole.zw, q + (scene.room.zw - p) / zoom);
    let half = max(high - low, vec2f(0.)) / 2.;
    let from_middle = q - (low + high) / 2.;
    let radius = min(scene.canvas.w, min(half.x, half.y));
    let edge = rounded(from_middle, half, radius);
    let cover = clamp(0.5 - edge * zoom, 0., 1.);
    var color = vec3f(0.);
    if cover < 1. {
        color = backdrop(p);
        let unit = min(scene.canvas.x, scene.canvas.y) / 1000.;
        if scene.options.x > 0. && scene.options.y > 0.5 {
            let far = rounded(from_middle - vec2f(0., 16. * unit), half - 6. * unit, radius);
            let near = rounded(from_middle - vec2f(0., 3. * unit), half, radius);
            let dark = 0.55 * soft(far, 22. * unit) + 0.25 * soft(near, 4. * unit);
            color *= 1. - scene.options.x * dark;
        }
    }
    if cover > 0. {
        // Each lens samples the original picture. Overlaps never compound.
        var sample_at = q;
        var power = 1.;
        var outline = 0.;
        for (var i = 0; i < 16; i += 2) {
            let how = scene.signs[i + 1];
            if bare || how.x == 0. { break; }
            if how.x == 4. {
                let box = scene.signs[i];
                let center = 0.5 * (box.xy + box.zw);
                let half_size = 0.5 * (box.zw - box.xy);
                let radius = min(12. / zoom, min(half_size.x, half_size.y));
                let dist = rounded(q - center, half_size, radius) * zoom;
                if dist < 0. {
                    power = 1. + how.y;
                    // Pin a lens touching the picture edge to that edge.
                    let inset = max(vec2f(1.), 0.02 * scene.frame.zw);
                    var anchor = select(center, box.xy, box.xy <= scene.frame.xy + inset);
                    anchor = select(anchor, box.zw, box.zw >= scene.frame.xy + scene.frame.zw - inset);
                    sample_at = anchor + (q - anchor) / power;
                }
                outline = max(outline, how.y * clamp(1.6 - abs(dist), 0., 1.));
            }
        }
        let uv = (sample_at - scene.frame.xy) / scene.frame.zw;
        var front = picture(uv, 1. / (scene.frame.zw * zoom * power));
        front = mix(front, vec3f(1.), 0.9 * outline);
        for (var i = 0; i < 16; i += 2) {
            if bare || scene.signs[i + 1].x == 0. {
                break;
            }
            // Redaction takes precedence in both source and output coordinates.
            let area = scene.signs[i];
            if scene.signs[i + 1].w > 0. && ((all(q >= area.xy) && all(q <= area.zw)) ||
                (all(sample_at >= area.xy) && all(sample_at <= area.zw))) {
                front = vec3f(0.12, 0.14, 0.19);
                break;
            }
            if scene.signs[i + 1].x == 3. && (boxed(q, scene.signs[i]) < 0. || boxed(sample_at, scene.signs[i]) < 0.) {
                front = hidden(sample_at, scene.signs[i].xy);
            }
        }
        if scene.rim.z > 0. {
            let half = scene.frame.zw / 2.;
            let beyond = rounded(q - scene.frame.xy - half, half, scene.rim.w);
            front = mix(front, rimmed(edge, zoom), clamp(0.5 + beyond * zoom, 0., 1.));
        }
        color = mix(color, front, cover);
    }
    if !bare && scene.signs[1].x > 0. {
        color = marked(color, q, zoom);
    }
    let ring = scene.ring;
    if !bare && ring.w > 0. {
        let from_ring = length(q - ring.xy);
        let width = ring.z * 0.09;
        let line = clamp(0.5 - (abs(from_ring - ring.z) - width) * zoom, 0., 1.);
        let fill = clamp(0.5 - (from_ring - ring.z) * zoom, 0., 1.);
        color = mix(color, vec3f(0.23, 0.51, 0.98), (line * 0.75 + fill * 0.16) * ring.w);
    }
    return color;
}

fn pointed(under: vec3f, q: vec2f, zoom: f32, moment: f32) -> vec3f {
    let pointer = mix(scene.pointer[0], scene.pointer[1], moment);
    if pointer.w <= 0. {
        return under;
    }
    // Each pointer drawing covers three pointer sizes, with its tip in the middle.
    let uv = (q - pointer.xy) / (pointer.z * 3.) + 0.5;
    if any(uv <= vec2f(0.)) || any(uv >= vec2f(1.)) {
        return under;
    }
    let texels = f32(textureDimensions(pointers).x) / (pointer.z * 3. * zoom);
    let art = textureSampleLevel(pointers, smooth_sampler, uv, i32(scene.options.w), max(log2(texels), 0.));
    return under * (1. - art.a * pointer.w) + art.rgb * pointer.w;
}

fn moment(i: i32, samples: i32) -> f32 {
    return (f32(i) + 0.5) / f32(samples);
}

fn draw(p: vec2f) -> vec3f {
    let samples = i32(scene.canvas.z);
    let middle = scene.canvas.xy / 2.;
    let open = scene.view[0];
    let q = (p - middle) / open.z + open.xy;
    var sum = vec3f(0.);
    if !bare && samples > 1 && any(open.xyz != scene.view[1].xyz) {
        for (var i = 0; i < samples; i++) {
            let view = mix(open, scene.view[1], moment(i, samples));
            let q = (p - middle) / view.z + view.xy;
            let part = pointed(ground(p, q, view.z), q, view.z, moment(i, samples));
            sum += part * part;
        }
        return sqrt(sum / f32(samples));
    }
    let under = ground(p, q, open.z);
    if bare {
        return under;
    }
    if samples <= 1 {
        return pointed(under, q, open.z, 0.);
    }
    // Only the pointer moves.
    let reach = 1.5 * max(scene.pointer[0].z, scene.pointer[1].z);
    let low = min(scene.pointer[0].xy, scene.pointer[1].xy) - reach;
    let high = max(scene.pointer[0].xy, scene.pointer[1].xy) + reach;
    if any(q < low) || any(q > high) {
        return under;
    }
    for (var i = 0; i < samples; i++) {
        let part = pointed(under, q, open.z, moment(i, samples));
        sum += part * part;
    }
    return sqrt(sum / f32(samples));
}

// The person stands on top of everything that zooms.
fn person(p: vec2f, under: vec3f) -> vec3f {
    let half = scene.person.zw / 2.;
    let from_middle = p - scene.person.xy - half;
    let radius = scene.over.x;
    let unit = min(scene.canvas.x, scene.canvas.y) / 1000.;
    let edge = rounded(from_middle, half, radius);
    let shade = 0.4 * soft(rounded(from_middle - vec2f(0., 5. * unit), half, radius), 9. * unit);
    var color = under * (1. - shade * scene.over.y);
    let cover = clamp(0.5 - edge, 0., 1.) * scene.over.y;
    if cover > 0. {
        let size = vec2f(textureDimensions(person_luma));
        let fit = min(size.x / scene.person.z, size.y / scene.person.w);
        var part = from_middle * fit / size;
        if scene.over.z > 0.5 {
            part.x = -part.x;
        }
        let uv = part + 0.5;
        // Averages the pixels under a smaller one.
        let n = i32(clamp(ceil(fit), 1., 4.));
        var sum = 0.;
        for (var j = 0; j < n; j++) {
            for (var i = 0; i < n; i++) {
                let offset = ((vec2f(f32(i), f32(j)) + 0.5) / f32(n) - 0.5) * fit / size;
                sum += textureSampleLevel(person_luma, smooth_sampler, uv + offset, 0.).r;
            }
        }
        let both = textureSampleLevel(person_chroma, smooth_sampler, uv, 0.).rg;
        color = mix(color, convert(sum / f32(n * n), both,0.,0.), cover);
    }
    return color;
}

@fragment
fn paint(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let p = (position.xy - scene.target_box.xy) * scene.canvas.xy / scene.target_box.zw;
    var color = draw(p);
    if !bare && scene.over.w > 0. {
        var cover = backdrop(p);
        if scene.options.y > 2.5 {
            // Letters have to stand out from any picture.
            cover *= 0.6;
        }
        color = mix(color, cover, scene.over.w);
    }
    if !bare && scene.over.y > 0. {
        color = person(p, color);
    }
    // Hides the steps that eight bits leave in a gradient.
    let noise = fract(52.9829189 * fract(dot(position.xy, vec2f(0.06711056, 0.00583715)))) - 0.5;
    // A screenshot without a background keeps clear corners.
    var cover = 1.;
    if !bare && scene.options.y < 0. {
        let whole = outer();
        let half = whole.zw / 2.;
        let radius = min(scene.canvas.w, min(half.x, half.y));
        let q = (p - scene.canvas.xy / 2.) / scene.view[0].z + scene.view[0].xy;
        cover = clamp(0.5 - rounded(q - whole.xy - half, half, radius) * scene.view[0].z, 0., 1.);
    }
    return vec4f(color + noise / 255. * cover, cover);
}

@group(0) @binding(0) var plate_sampler: sampler;
@group(1) @binding(0) var plate: texture_2d<f32>;

struct Spot {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
    @location(1) opacity: f32,
}

// `area` is left, top, right and bottom in the clip space of the video.
@vertex
fn plate_corner(
    @builtin(vertex_index) i: u32,
    @location(0) area: vec4f,
    @location(1) opacity: f32,
) -> Spot {
    let uv = vec2f(f32(i & 1u), f32(i >> 1u));
    return Spot(vec4f(mix(area.xy, area.zw, uv), 0., 1.), uv, opacity);
}

@fragment
fn plate_paint(spot: Spot) -> @location(0) vec4f {
    return textureSampleLevel(plate, plate_sampler, spot.uv, 0.) * spot.opacity;
}
