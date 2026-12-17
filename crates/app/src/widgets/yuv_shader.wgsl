struct Uniforms {
    // Aspect-fit rect in UV space: xy = offset, zw = size
    rect_min: vec2<f32>,
    rect_size: vec2<f32>,
    color_matrix: u32, // 0 = BT.709, 1 = BT.601, 2 = BT.2020
    has_frame: u32,
    target_is_srgb: u32,
    is_full_range: u32,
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

fn srgb_channel_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

fn srgb_to_linear(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        srgb_channel_to_linear(rgb.r),
        srgb_channel_to_linear(rgb.g),
        srgb_channel_to_linear(rgb.b),
    );
}

fn encode_target(srgb: vec3<f32>) -> vec4<f32> {
    let clamped = clamp(srgb, vec3<f32>(0.0), vec3<f32>(1.0));
    if uniforms.target_is_srgb != 0u {
        return vec4<f32>(srgb_to_linear(clamped), 1.0);
    }
    return vec4<f32>(clamped, 1.0);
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
    let letterbox_srgb = vec3<f32>(0.035, 0.037, 0.043);
    if uniforms.has_frame == 0u {
        return encode_target(letterbox_srgb);
    }

    let local_uv = (in.uv - uniforms.rect_min) / max(uniforms.rect_size, vec2<f32>(0.0001, 0.0001));
    if local_uv.x < 0.0 || local_uv.x > 1.0 || local_uv.y < 0.0 || local_uv.y > 1.0 {
        return encode_target(letterbox_srgb);
    }

    // Explicit LOD 0.0 sampling satisfies WGSL uniform control flow rules inside non-uniform branch.
    // MPEG-2 / H.264 / H.265 4:2:0 default chroma siting is horizontally left-sited (co-sited with
    // even luma columns) and vertically centered: shift chroma UV by +0.5 luma texels horizontally.
    let y_dims = vec2<f32>(textureDimensions(y_tex, 0));
    let uv_chroma = vec2<f32>(local_uv.x + 0.5 / max(y_dims.x, 1.0), local_uv.y);

    let y_raw = textureSampleLevel(y_tex, frame_sampler, local_uv, 0.0).r;
    let u_raw = textureSampleLevel(u_tex, frame_sampler, uv_chroma, 0.0).r;
    let v_raw = textureSampleLevel(v_tex, frame_sampler, uv_chroma, 0.0).r;

    var y: f32;
    var u: f32;
    var v: f32;
    if uniforms.is_full_range != 0u {
        // Full-swing (PC / yuvj420p) range: Y in [0, 255], Cb/Cr centered at 128
        y = y_raw;
        u = u_raw - 128.0 / 255.0;
        v = v_raw - 128.0 / 255.0;
    } else {
        // Studio-swing (TV / limited range): Y in [16, 235], Cb/Cr in [16, 240]
        y = (y_raw - 16.0 / 255.0) * (255.0 / 219.0);
        u = (u_raw - 128.0 / 255.0) * (255.0 / 224.0);
        v = (v_raw - 128.0 / 255.0) * (255.0 / 224.0);
    }

    var rgb: vec3<f32>;
    if uniforms.color_matrix == 1u {
        // BT.601
        rgb = vec3<f32>(
            y + 1.402 * v,
            y - 0.344136 * u - 0.714136 * v,
            y + 1.772 * u,
        );
    } else if uniforms.color_matrix == 2u {
        // BT.2020
        rgb = vec3<f32>(
            y + 1.4746 * v,
            y - 0.164553 * u - 0.571353 * v,
            y + 1.8814 * u,
        );
    } else {
        // BT.709
        rgb = vec3<f32>(
            y + 1.5748 * v,
            y - 0.187324 * u - 0.468124 * v,
            y + 1.8556 * u,
        );
    }

    return encode_target(rgb);
}
