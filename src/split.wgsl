// Splits a frame into light and colour as BT.709 video has them.

@group(0) @binding(0) var frame: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> whole: array<u32>;
// The step to begin at, and the words in a row.
@group(0) @binding(2) var<uniform> start: vec4u;

fn at(x: i32, y: i32) -> vec3f {
    let last = vec2i(textureDimensions(frame)) - 1;
    return textureLoad(frame, clamp(vec2i(x, y), vec2i(0), last), 0).rgb;
}

// Two rows of four pixels give two words of light and one of colour, so every
// pixel is read once for both.
@compute @workgroup_size(8, 8)
fn split(@builtin(global_invocation_id) step: vec3u) {
    let id = step.xy + start.xy;
    let height = textureDimensions(frame).y;
    let row = start.z;
    if id.x >= row || id.y >= height / 2u {
        return;
    }
    let x = i32(id.x) * 4;
    let y = id.y * 2u;
    var left = vec3f(0.);
    var right = vec3f(0.);
    for (var j = 0u; j < 2u; j++) {
        let v = i32(y + j);
        let a = at(x, v);
        let b = at(x + 1, v);
        let c = at(x + 2, v);
        let d = at(x + 3, v);
        let weights = vec3f(46.559, 156.629, 15.812);
        let light = vec4f(dot(a, weights), dot(b, weights), dot(c, weights), dot(d, weights));
        whole[(y + j) * row + id.x] = pack4x8unorm((light + 16.) / 255.);
        left += at(x - 1, v) + 2. * a + b;
        right += b + 2. * c + d;
    }
    let u = vec3f(-25.664, -86.336, 112.);
    let v = vec3f(112., -101.73, -10.27);
    let uv = vec4f(dot(left / 8., u), dot(left / 8., v), dot(right / 8., u), dot(right / 8., v));
    whole[(height + id.y) * row + id.x] = pack4x8unorm((uv + 128.) / 255.);
}
