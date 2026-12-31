struct PointLight {
    position_range: vec4<f32>,
    color: vec4<f32>,
};

struct Globals {
    view_proj: mat4x4<f32>,
    inverse_view_proj: mat4x4<f32>,
    light_view_proj: mat4x4<f32>,
    // w: render mode
    eye: vec4<f32>,
    // xyz points towards the sun, w: shadows enabled
    sun_direction: vec4<f32>,
    sun_color: vec4<f32>,
    sky_top: vec4<f32>,
    // w: ambient strength
    sky_horizon: vec4<f32>,
    point_count: vec4<u32>,
    points: array<PointLight, 16>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(1) @binding(0) var shadow_map: texture_depth_2d;
@group(1) @binding(1) var shadow_sampler: sampler_comparison;

const PI: f32 = 3.14159265;
const MODE_NORMALS: f32 = 1.0;
const MODE_FLAT: f32 = 2.0;

struct Instance {
    @location(2) model_0: vec4<f32>,
    @location(3) model_1: vec4<f32>,
    @location(4) model_2: vec4<f32>,
    @location(5) model_3: vec4<f32>,
    // rgb: linear colour
    @location(6) color: vec4<f32>,
    // metallic, roughness, emissive, checker size
    @location(7) params: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) params: vec4<f32>,
};

fn model_of(i: Instance) -> mat4x4<f32> {
    return mat4x4<f32>(i.model_0, i.model_1, i.model_2, i.model_3);
}

@vertex
fn vs_main(
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    instance: Instance,
) -> VsOut {
    let model = model_of(instance);
    let a = model[0].xyz;
    let b = model[1].xyz;
    let c = model[2].xyz;
    // The cofactor matrix is the inverse transpose times the determinant.
    let cofactor = mat3x3<f32>(cross(b, c), cross(c, a), cross(a, b));
    let orientation = select(1.0, -1.0, dot(a, cross(b, c)) < 0.0);
    let world = model * vec4<f32>(position, 1.0);
    var out: VsOut;
    out.clip = g.view_proj * world;
    out.world = world.xyz;
    out.normal = orientation * (cofactor * normal);
    out.color = instance.color;
    out.params = instance.params;
    return out;
}

@vertex
fn vs_shadow(
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    instance: Instance,
) -> @builtin(position) vec4<f32> {
    return g.light_view_proj * model_of(instance) * vec4<f32>(position, 1.0);
}

fn aces(x: vec3<f32>) -> vec3<f32> {
    let v = (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
    return clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
}

// Cook-Torrance with a GGX lobe and Lambert diffuse, times N.L.
fn brdf(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, base: vec3<f32>, metallic: f32, roughness: f32) -> vec3<f32> {
    let n_l = dot(n, l);
    if n_l <= 0.0 {
        return vec3<f32>(0.0);
    }
    let h = normalize(v + l);
    let n_v = max(dot(n, v), 1e-4);
    let n_h = max(dot(n, h), 0.0);
    let v_h = max(dot(v, h), 0.0);
    let a = roughness * roughness;
    let a2 = a * a;
    let d_term = n_h * n_h * (a2 - 1.0) + 1.0;
    let d = a2 / (PI * d_term * d_term);
    let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
    let vis = 0.25 / ((n_v * (1.0 - k) + k) * (n_l * (1.0 - k) + k));
    let f0 = mix(vec3<f32>(0.04), base, metallic);
    let f = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - v_h, 5.0);
    let diffuse = (vec3<f32>(1.0) - f) * (1.0 - metallic) * base / PI;
    return (diffuse + f * d * vis) * n_l;
}

fn sky_color(direction: vec3<f32>) -> vec3<f32> {
    if direction.y >= 0.0 {
        return mix(g.sky_horizon.rgb, g.sky_top.rgb, pow(direction.y, 0.6));
    }
    let ground = g.sky_horizon.rgb * 0.35;
    return mix(g.sky_horizon.rgb, ground, clamp(-direction.y * 4.0, 0.0, 1.0));
}

fn shadow(world: vec3<f32>, n: vec3<f32>) -> f32 {
    if g.sun_direction.w < 0.5 {
        return 1.0;
    }
    let p = g.light_view_proj * vec4<f32>(world + n * 0.02, 1.0);
    let uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    if any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) || p.z > 1.0 {
        return 1.0;
    }
    let texel = 1.0 / vec2<f32>(textureDimensions(shadow_map));
    var lit = 0.0;
    for (var x = -1; x <= 1; x++) {
        for (var y = -1; y <= 1; y++) {
            let offset = vec2<f32>(f32(x), f32(y)) * texel;
            lit += textureSampleCompareLevel(shadow_map, shadow_sampler, uv + offset, p.z - 0.0015);
        }
    }
    return lit / 9.0;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let v = normalize(g.eye.xyz - in.world);
    var n = normalize(in.normal);
    if dot(n, v) < 0.0 {
        n = -n;
    }
    if g.eye.w == MODE_NORMALS {
        return vec4<f32>(pow(n * 0.5 + 0.5, vec3<f32>(2.2)), 1.0);
    }
    if g.eye.w == MODE_FLAT {
        return vec4<f32>(in.color.rgb * (0.55 + 0.45 * max(dot(n, v), 0.0)), 1.0);
    }
    var base = in.color.rgb;
    let tile = in.params.w;
    if tile > 0.0 {
        let cell = floor((in.world + vec3<f32>(0.0013)) / tile);
        if (i32(cell.x + cell.y + cell.z) & 1) == 1 {
            base *= 0.6;
        }
    }
    let metallic = in.params.x;
    let roughness = clamp(in.params.y, 0.05, 1.0);

    var color = brdf(n, v, g.sun_direction.xyz, base, metallic, roughness)
        * g.sun_color.rgb * shadow(in.world, n);
    for (var i = 0u; i < g.point_count.x; i++) {
        let light = g.points[i];
        let to_light = light.position_range.xyz - in.world;
        let distance = length(to_light);
        let ratio = distance / max(light.position_range.w, 1e-3);
        let window = clamp(1.0 - ratio * ratio * ratio * ratio, 0.0, 1.0);
        let attenuation = window * window / (distance * distance + 1.0);
        color += brdf(n, v, to_light / max(distance, 1e-4), base, metallic, roughness)
            * light.color.rgb * attenuation * PI;
    }

    // Sky lit ambient with a cheap reflection for metals.
    let ambient = g.sky_horizon.w;
    let up = n.y * 0.5 + 0.5;
    // A neutral fill keeps shadowed sides readable under dark skies.
    let sky_light = (mix(g.sky_horizon.rgb * 0.5, g.sky_top.rgb + g.sky_horizon.rgb, up) + vec3<f32>(0.14)) * ambient;
    let f0 = mix(vec3<f32>(0.04), base, metallic);
    let reflected = reflect(-v, n);
    // Two soft studio lights keep metals readable under dull skies.
    let studio = pow(max(dot(reflected, normalize(vec3<f32>(-0.4, 0.6, 0.7))), 0.0), 6.0) * 0.7
        + pow(max(dot(reflected, normalize(vec3<f32>(0.8, 0.25, -0.5))), 0.0), 12.0) * 0.5;
    let mirror = mix(sky_color(reflected) + vec3<f32>(0.08 + studio), sky_light + vec3<f32>(0.08), roughness);
    color += base * (1.0 - metallic) * sky_light;
    color += f0 * mirror * (1.0 - roughness * 0.5) * (ambient + 0.4);
    color += base * in.params.z;

    // Glass: an edge-on view reflects more, so it covers more. Opaque surfaces
    // need exactly 1: coverage dithering drops samples even at 0.999, and
    // interpolating 1.0 across a triangle does not always give 1.0 back.
    var alpha = 1.0;
    if in.color.a < 0.99 {
        let edge = pow(1.0 - max(dot(n, v), 0.0), 3.0);
        alpha = mix(in.color.a, 1.0, edge);
        color += sky_color(reflected) * edge + vec3<f32>(studio * 0.3);
    }
    return vec4<f32>(aces(color), alpha);
}

struct Background {
    @builtin(position) clip: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

@vertex
fn vs_sky(@builtin(vertex_index) i: u32) -> Background {
    let corner = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    var out: Background;
    out.clip = vec4<f32>(corner, 0.0, 1.0);
    out.ndc = corner;
    return out;
}

@fragment
fn fs_sky(in: Background) -> @location(0) vec4<f32> {
    let far = g.inverse_view_proj * vec4<f32>(in.ndc, 1.0, 1.0);
    let near = g.inverse_view_proj * vec4<f32>(in.ndc, 0.0, 1.0);
    let direction = normalize(far.xyz / far.w - near.xyz / near.w);
    return vec4<f32>(sky_color(direction), 1.0);
}

struct GridOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
};

@vertex
fn vs_grid(@builtin(vertex_index) i: u32) -> GridOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, 1.0), vec2<f32>(-1.0, 1.0),
    );
    let center = floor(g.eye.xz);
    let p = corners[i] * 80.0 + center;
    var out: GridOut;
    // Slightly below zero so floors at y = 0 win the depth test.
    out.world = vec3<f32>(p.x, -0.002, p.y);
    out.clip = g.view_proj * vec4<f32>(out.world, 1.0);
    return out;
}

fn grid_line(p: vec2<f32>, spacing: f32) -> f32 {
    let q = p / spacing;
    let width = fwidth(q);
    let d = abs(fract(q - 0.5) - 0.5) / max(width, vec2<f32>(1e-5));
    return 1.0 - min(min(d.x, d.y), 1.0);
}

@fragment
fn fs_grid(in: GridOut) -> @location(0) vec4<f32> {
    let minor = grid_line(in.world.xz, 1.0) * 0.35;
    let major = grid_line(in.world.xz, 10.0) * 0.7;
    var color = vec3<f32>(0.35);
    var alpha = max(minor, major);
    let w = fwidth(in.world.xz);
    if abs(in.world.z) < w.y {
        color = vec3<f32>(0.75, 0.12, 0.12);
        alpha = 0.9;
    }
    if abs(in.world.x) < w.x {
        color = vec3<f32>(0.12, 0.25, 0.8);
        alpha = 0.9;
    }
    let fade = 1.0 - smoothstep(15.0, 70.0, distance(in.world, g.eye.xyz));
    return vec4<f32>(color, alpha * fade);
}

struct LineOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_line(@location(0) position: vec3<f32>, @location(1) color: vec4<f32>) -> LineOut {
    var out: LineOut;
    out.clip = g.view_proj * vec4<f32>(position, 1.0);
    out.color = color;
    return out;
}

@fragment
fn fs_line(in: LineOut) -> @location(0) vec4<f32> {
    return in.color;
}
