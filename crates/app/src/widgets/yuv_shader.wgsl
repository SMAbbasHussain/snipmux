struct Uniforms {
    // Aspect-fit rect in UV space: xy = offset, zw = size
    rect_min: vec2<f32>,
    rect_size: vec2<f32>,
    color_matrix: u32, // 0 = BT.709, 1 = BT.601
    has_frame: u32,
    _pad0: u32,
    _pad1: u32,
}

@group(0) @binding(0) var<uniform> uniforms: Uniforms;
@group(0) @binding(1) var frame_sampler: sampler;
@group(0) @binding(2) var y_tex: texture_2d<f32>;
@group(0) @binding(3) var u_tex: texture_2d<f32>;
@group(0) @binding(4) var v_tex: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    // Full-screen triangle covering clip space [-1, 1] x [-1, 1].
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 3.0,  1.0),
    );
    var uvs = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 2.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(2.0, 0.0),
    );
    var out: VsOut;
    out.pos = vec4<f32>(positions[idx], 0.0, 1.0);
    out.uv = uvs[idx];
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let letterbox = vec4<f32>(0.028, 0.033, 0.043, 1.0);
    if uniforms.has_frame == 0u {
        return letterbox;
    }

    let local_uv = (in.uv - uniforms.rect_min) / max(uniforms.rect_size, vec2<f32>(0.0001, 0.0001));
    if local_uv.x < 0.0 || local_uv.x > 1.0 || local_uv.y < 0.0 || local_uv.y > 1.0 {
        return letterbox;
    }

    // Studio-swing (TV range) YUV420p -> linear-ish display sRGB
    let y_raw = textureSample(y_tex, frame_sampler, local_uv).r;
    let u_raw = textureSample(u_tex, frame_sampler, local_uv).r;
    let v_raw = textureSample(v_tex, frame_sampler, local_uv).r;

    let y = (y_raw - 16.0 / 255.0) * (255.0 / 219.0);
    let u = (u_raw - 128.0 / 255.0) * (255.0 / 224.0);
    let v = (v_raw - 128.0 / 255.0) * (255.0 / 224.0);

    var rgb: vec3<f32>;
    if uniforms.color_matrix == 1u {
        // BT.601
        rgb = vec3<f32>(
            y + 1.402 * v,
            y - 0.344136 * u - 0.714136 * v,
            y + 1.772 * u,
        );
    } else {
        // BT.709
        rgb = vec3<f32>(
            y + 1.5748 * v,
            y - 0.187324 * u - 0.468124 * v,
            y + 1.8556 * u,
        );
    }

    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
