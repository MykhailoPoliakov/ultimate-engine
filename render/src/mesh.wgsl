struct Camera {
    view_proj: mat4x4<f32>,
};

@group(0) @binding(0) var<uniform> camera: Camera;

struct VsIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) model_0: vec4<f32>,
    @location(3) model_1: vec4<f32>,
    @location(4) model_2: vec4<f32>,
    @location(5) model_3: vec4<f32>,
};

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) normal: vec3<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    let model = mat4x4<f32>(in.model_0, in.model_1, in.model_2, in.model_3);
    var out: VsOut;
    out.pos = camera.view_proj * model * vec4<f32>(in.position, 1.0);
    let a = model[0].xyz;
    let b = model[1].xyz;
    let c = model[2].xyz;
    let cofactor = mat3x3<f32>(cross(b, c), cross(c, a), cross(a, b));
    let determinant = dot(a, cross(b, c));
    // The cofactor matrix is inverse-transpose times the determinant.
    let orientation = select(1.0, -1.0, determinant < 0.0);
    out.normal = orientation * cofactor * in.normal;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let light = normalize(vec3<f32>(0.4, 1.0, 0.6));
    let normal_length = length(in.normal);
    var diffuse = 0.0;
    if normal_length > 0.0 {
        diffuse = max(dot(in.normal / normal_length, light), 0.0);
    }
    let base = vec3<f32>(0.8, 0.8, 0.85);
    return vec4<f32>(base * (0.25 + 0.75 * diffuse), 1.0);
}
