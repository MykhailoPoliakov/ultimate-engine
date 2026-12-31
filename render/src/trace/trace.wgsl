// Unidirectional path tracer with next event estimation and multiple importance
// sampling. One dispatch adds one sample to every pixel.

const PI: f32 = 3.14159265358979;
const INV_PI: f32 = 0.31830988618;
const INF: f32 = 1e30;
const MIN_ALPHA: f32 = 0.0004;
const FOG_ALBEDO: f32 = 0.92;
const NONE: u32 = 0xffffffffu;

const FLAG_CAUSTICS: u32 = 1u;
const FLAG_NEE: u32 = 2u;
const FLAG_UNIFORM_SKY: u32 = 4u;

struct Params {
    eye: vec4<f32>,      // w: lens radius
    right: vec4<f32>,    // w: focus distance
    up: vec4<f32>,       // w: tan(fov / 2)
    forward: vec4<f32>,  // w: aspect
    sky_top: vec4<f32>,  // w: strength
    sky_horizon: vec4<f32>, // w: fill light
    sun_direction: vec4<f32>, // w: cos of angular radius
    sun_irradiance: vec4<f32>, // w: 1 if there is a sun
    fog_min: vec4<f32>,  // w: density
    fog_max: vec4<f32>,  // w: anisotropy
    size: vec4<u32>,     // width, height, seed, light kinds (3)
    counts: vec4<u32>,   // lights, emitters, instances, max bounces
    misc: vec4<f32>,     // clamp, emitter total weight, flags, unused
    lut: array<vec4<f32>, 128>,
};

struct Node {
    lo: vec3<f32>,
    first: u32,
    hi: vec3<f32>,
    count: u32,
};

struct Triangle {
    v0: vec3<f32>,
    n0: u32,
    e1: vec3<f32>,
    n1: u32,
    e2: vec3<f32>,
    n2: u32,
};

struct Instance {
    inverse: mat4x4<f32>,
    root: u32,
    material: u32,
    pad0: u32,
    pad1: u32,
};

struct Material {
    base: vec4<f32>,   // rgb, metallic
    params: vec4<f32>, // roughness, transmission, ior, emission
    extra: vec4<f32>,  // coat, checker
};

struct PointLight {
    position: vec4<f32>, // w: radius
    color: vec4<f32>,    // w: range
};

struct Emitter {
    v0: vec3<f32>,
    cdf: f32,
    e1: vec3<f32>,
    area: f32,
    e2: vec3<f32>,
    material: u32,
};

struct Aux {
    albedo: vec4<f32>, // sum of albedo, w: sum of luminance squared
    normal: vec4<f32>, // sum of normals, w: sum of depth
};

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var<storage, read> nodes: array<Node>;
@group(0) @binding(2) var<storage, read> triangles: array<Triangle>;
@group(0) @binding(3) var<storage, read> instances: array<Instance>;
@group(0) @binding(4) var<storage, read> materials: array<Material>;
@group(0) @binding(5) var<storage, read> lights: array<PointLight>;
@group(0) @binding(6) var<storage, read> emitters: array<Emitter>;
@group(0) @binding(7) var<storage, read_write> accum: array<vec4<f32>>;
@group(0) @binding(8) var<storage, read_write> aux: array<Aux>;

var<private> rng: u32;

fn pcg(v: u32) -> u32 {
    let state = v * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

fn rand() -> f32 {
    rng = pcg(rng);
    return f32(rng >> 8u) * (1.0 / 16777216.0);
}

fn rand2() -> vec2<f32> {
    return vec2<f32>(rand(), rand());
}

fn luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn flag(bit: u32) -> bool {
    return (u32(p.misc.z) & bit) != 0u;
}

fn basis(n: vec3<f32>) -> mat3x3<f32> {
    let s = select(-1.0, 1.0, n.z >= 0.0);
    let a = -1.0 / (s + n.z);
    let b = n.x * n.y * a;
    let t = vec3<f32>(1.0 + s * n.x * n.x * a, s * b, -s * n.x);
    let bt = vec3<f32>(b, s + n.y * n.y * a, -n.y);
    return mat3x3<f32>(t, bt, n);
}

// ---- geometry -------------------------------------------------------------

struct Hit {
    t: f32,
    instance: u32,
    triangle: u32,
    u: f32,
    v: f32,
};

fn safe_inverse(d: vec3<f32>) -> vec3<f32> {
    let tiny = vec3<f32>(1e-12);
    return 1.0 / select(d, select(-tiny, tiny, d >= vec3<f32>(0.0)), abs(d) < tiny);
}

fn hit_box(index: u32, origin: vec3<f32>, inverse: vec3<f32>, t_max: f32) -> f32 {
    let t0 = (nodes[index].lo - origin) * inverse;
    let t1 = (nodes[index].hi - origin) * inverse;
    let near = min(t0, t1);
    let far = max(t0, t1);
    let enter = max(max(near.x, near.y), max(near.z, 0.0));
    let leave = min(min(far.x, far.y), min(far.z, t_max));
    return select(INF, enter, enter <= leave * 1.0000004);
}

// Returns (t, u, v), with t < 0 for a miss.
fn hit_triangle(index: u32, origin: vec3<f32>, direction: vec3<f32>, t_max: f32) -> vec3<f32> {
    let tri = triangles[index];
    let h = cross(direction, tri.e2);
    let a = dot(tri.e1, h);
    if abs(a) < 1e-18 {
        return vec3<f32>(-1.0);
    }
    let f = 1.0 / a;
    let s = origin - tri.v0;
    let u = f * dot(s, h);
    if u < 0.0 || u > 1.0 {
        return vec3<f32>(-1.0);
    }
    let q = cross(s, tri.e1);
    let v = f * dot(direction, q);
    if v < 0.0 || u + v > 1.0 {
        return vec3<f32>(-1.0);
    }
    let t = f * dot(tri.e2, q);
    if t <= 0.0 || t >= t_max {
        return vec3<f32>(-1.0);
    }
    return vec3<f32>(t, u, v);
}

// The ray is transformed into the mesh without normalising, so t is shared.
fn trace_mesh(id: u32, origin: vec3<f32>, direction: vec3<f32>, hit: ptr<function, Hit>, any_hit: bool) -> bool {
    let inst = instances[id];
    let o = (inst.inverse * vec4<f32>(origin, 1.0)).xyz;
    let d = (inst.inverse * vec4<f32>(direction, 0.0)).xyz;
    let inverse = safe_inverse(d);
    var stack: array<u32, 48>;
    var top = 0u;
    var node = inst.root;
    if hit_box(node, o, inverse, (*hit).t) >= INF {
        return false;
    }
    loop {
        let n = nodes[node];
        if n.count > 0u {
            for (var i = n.first; i < n.first + n.count; i++) {
                let r = hit_triangle(i, o, d, (*hit).t);
                if r.x > 0.0 {
                    *hit = Hit(r.x, id, i, r.y, r.z);
                    if any_hit {
                        return true;
                    }
                }
            }
        } else {
            var near = n.first;
            var far = n.first + 1u;
            var t_near = hit_box(near, o, inverse, (*hit).t);
            var t_far = hit_box(far, o, inverse, (*hit).t);
            if t_far < t_near {
                let swap = near;
                near = far;
                far = swap;
                let t = t_near;
                t_near = t_far;
                t_far = t;
            }
            if t_near < INF {
                if t_far < INF {
                    stack[top] = far;
                    top++;
                }
                node = near;
                continue;
            }
        }
        if top == 0u {
            break;
        }
        top--;
        node = stack[top];
    }
    return false;
}

fn intersect(origin: vec3<f32>, direction: vec3<f32>, t_max: f32, any_hit: bool) -> Hit {
    var hit = Hit(t_max, NONE, 0u, 0.0, 0.0);
    if p.counts.z == 0u {
        return hit;
    }
    let inverse = safe_inverse(direction);
    var stack: array<u32, 48>;
    var top = 0u;
    var node = 0u;
    if hit_box(node, origin, inverse, t_max) >= INF {
        return hit;
    }
    loop {
        let n = nodes[node];
        if n.count > 0u {
            for (var i = n.first; i < n.first + n.count; i++) {
                if trace_mesh(i, origin, direction, &hit, any_hit) {
                    return hit;
                }
            }
        } else {
            var near = n.first;
            var far = n.first + 1u;
            var t_near = hit_box(near, origin, inverse, hit.t);
            var t_far = hit_box(far, origin, inverse, hit.t);
            if t_far < t_near {
                let swap = near;
                near = far;
                far = swap;
                let t = t_near;
                t_near = t_far;
                t_far = t;
            }
            if t_near < INF {
                if t_far < INF {
                    stack[top] = far;
                    top++;
                }
                node = near;
                continue;
            }
        }
        if top == 0u {
            break;
        }
        top--;
        node = stack[top];
    }
    return hit;
}

// Waechter and Binder: moves a point off its surface without self hits.
fn offset_ray(position: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let of_i = vec3<i32>(n * 256.0);
    let bits = bitcast<vec3<i32>>(position) + select(of_i, -of_i, position < vec3<f32>(0.0));
    let moved = bitcast<vec3<f32>>(bits);
    return select(moved, position + n * (1.0 / 65536.0), abs(position) < vec3<f32>(1.0 / 32.0));
}

fn decode_normal(packed: u32) -> vec3<f32> {
    let e = unpack2x16snorm(packed);
    var n = vec3<f32>(e, 1.0 - abs(e.x) - abs(e.y));
    if n.z < 0.0 {
        let s = select(vec2<f32>(-1.0), vec2<f32>(1.0), n.xy >= vec2<f32>(0.0));
        n = vec3<f32>((1.0 - abs(n.yx)) * s, n.z);
    }
    return normalize(n);
}

struct Surface {
    position: vec3<f32>,
    geometric: vec3<f32>, // towards the side the ray came from
    normal: vec3<f32>,
    front: bool,
    color: vec3<f32>,
    material: u32,
};

fn checker(color: vec3<f32>, position: vec3<f32>, size: f32) -> vec3<f32> {
    if size > 0.0 {
        let cell = vec3<i32>(floor((position + vec3<f32>(0.0013)) / size));
        if ((cell.x + cell.y + cell.z) & 1) == 1 {
            return color * 0.6;
        }
    }
    return color;
}

fn surface_at(hit: Hit, origin: vec3<f32>, direction: vec3<f32>) -> Surface {
    let tri = triangles[hit.triangle];
    let inst = instances[hit.instance];
    let m = mat3x3<f32>(inst.inverse[0].xyz, inst.inverse[1].xyz, inst.inverse[2].xyz);
    // The inverse transpose keeps normals pointing outwards, mirrored or not.
    let to_world = transpose(m);
    var ng = normalize(to_world * cross(tri.e1, tri.e2));
    let local = decode_normal(tri.n0) * (1.0 - hit.u - hit.v) + decode_normal(tri.n1) * hit.u
        + decode_normal(tri.n2) * hit.v;
    var ns = normalize(to_world * local);
    if dot(ns, ng) < 0.0 {
        ng = -ng;
    }
    var s: Surface;
    s.front = dot(direction, ng) < 0.0;
    if !s.front {
        ng = -ng;
        ns = -ns;
    }
    // Shading normals that face away would leave black rims.
    if dot(ns, -direction) <= 0.01 {
        ns = ng;
    }
    s.position = origin + direction * hit.t;
    s.geometric = ng;
    s.normal = ns;
    s.material = inst.material;
    let material = materials[inst.material];
    s.color = checker(material.base.rgb, s.position, material.extra.y);
    return s;
}

// ---- microfacets ----------------------------------------------------------

fn d_ggx(h: vec3<f32>, a: f32) -> f32 {
    let a2 = a * a;
    let k = h.z * h.z * (a2 - 1.0) + 1.0;
    return a2 / (PI * k * k);
}

fn lambda_ggx(w: vec3<f32>, a: f32) -> f32 {
    let z2 = max(w.z * w.z, 1e-12);
    return (sqrt(1.0 + a * a * (w.x * w.x + w.y * w.y) / z2) - 1.0) * 0.5;
}

// Visible normal sampling with spherical caps (Dupuy and Benyoub).
fn sample_vndf(wo: vec3<f32>, a: f32, u: vec2<f32>) -> vec3<f32> {
    let v = normalize(vec3<f32>(a * wo.x, a * wo.y, wo.z));
    let phi = 2.0 * PI * u.x;
    let z = (1.0 - u.y) * (1.0 + v.z) - v.z;
    let s = sqrt(clamp(1.0 - z * z, 0.0, 1.0));
    let h = vec3<f32>(s * cos(phi), s * sin(phi), z) + v;
    return normalize(vec3<f32>(a * h.x, a * h.y, max(h.z, 1e-7)));
}

// Directional albedo of GGX as (scale, bias) of the Schlick F0, from a table.
fn ggx_albedo(cos_theta: f32, roughness: f32) -> vec2<f32> {
    let x = clamp(cos_theta * 16.0 - 0.5, 0.0, 15.0);
    let y = clamp(roughness * 16.0 - 0.5, 0.0, 15.0);
    let x0 = u32(x);
    let y0 = u32(y);
    let x1 = min(x0 + 1u, 15u);
    let y1 = min(y0 + 1u, 15u);
    let fx = x - f32(x0);
    let fy = y - f32(y0);
    let a = mix(lut_at(x0, y0), lut_at(x1, y0), fx);
    let b = mix(lut_at(x0, y1), lut_at(x1, y1), fx);
    return mix(a, b, fy);
}

fn lut_at(x: u32, y: u32) -> vec2<f32> {
    let i = y * 16u + x;
    let v = p.lut[i / 2u];
    return select(v.zw, v.xy, (i & 1u) == 0u);
}

fn schlick(f0: vec3<f32>, cos_theta: f32) -> vec3<f32> {
    let m = clamp(1.0 - cos_theta, 0.0, 1.0);
    let m2 = m * m;
    return f0 + (vec3<f32>(1.0) - f0) * (m2 * m2 * m);
}

fn fresnel_dielectric(cos_i: f32, eta: f32) -> f32 {
    let sin2_t = (1.0 - cos_i * cos_i) / (eta * eta);
    if sin2_t >= 1.0 {
        return 1.0;
    }
    let cos_t = sqrt(1.0 - sin2_t);
    let rs = (cos_i - eta * cos_t) / (cos_i + eta * cos_t);
    let rp = (eta * cos_i - cos_t) / (eta * cos_i + cos_t);
    return 0.5 * (rs * rs + rp * rp);
}

// ---- the opaque material: coat over metal/plastic -------------------------

struct Lobes {
    color: vec3<f32>,
    f0: vec3<f32>,
    alpha: f32,
    roughness: f32,
    coat: f32,
    coat_reflect: f32,  // how much the coat takes away from below
    diffuse: vec3<f32>,
    compensation: vec3<f32>,
    weights: vec3<f32>, // coat, specular, diffuse sampling probabilities
    coat_alpha: f32,
};

const COAT_ALPHA: f32 = 0.0009;

// `blur` is the least roughness allowed this far along the path.
fn lobes(s: Surface, wo: vec3<f32>, blur: f32) -> Lobes {
    let m = materials[s.material];
    var l: Lobes;
    l.roughness = max(clamp(m.params.x, 0.0, 1.0), sqrt(blur));
    l.alpha = max(l.roughness * l.roughness, MIN_ALPHA);
    l.coat_alpha = max(COAT_ALPHA, blur);
    l.color = s.color;
    let ior = m.params.z;
    let f = (ior - 1.0) / (ior + 1.0);
    let metallic = m.base.w;
    l.f0 = mix(vec3<f32>(f * f), s.color, metallic);
    let n_v = max(wo.z, 1e-4);
    let ab = ggx_albedo(n_v, l.roughness);
    // Returns the energy lost to multiple bounces between microfacets.
    let single = max(ab.x + ab.y, 0.05);
    l.compensation = vec3<f32>(1.0) + l.f0 * (1.0 / single - 1.0);
    let specular = (l.f0 * ab.x + vec3<f32>(ab.y)) * l.compensation;
    l.diffuse = s.color * (1.0 - metallic) * max(vec3<f32>(1.0) - specular, vec3<f32>(0.0));
    l.coat = m.extra.x;
    let coat_ab = ggx_albedo(n_v, 0.03);
    l.coat_reflect = l.coat * (0.04 * coat_ab.x + coat_ab.y);
    // Reflections are sampled more often than their strength, or they would
    // be noisy; the pdf accounts for it.
    var w = vec3<f32>(max(l.coat_reflect, 0.2 * l.coat), max(luminance(specular), 0.15), luminance(l.diffuse));
    l.weights = w / max(w.x + w.y + w.z, 1e-6);
    return l;
}

// BSDF times cosine, and the pdf of sampling wi.
fn evaluate(l: Lobes, wo: vec3<f32>, wi: vec3<f32>) -> vec4<f32> {
    if wi.z <= 0.0 || wo.z <= 0.0 {
        return vec4<f32>(0.0);
    }
    let h = normalize(wo + wi);
    let cos_h = max(dot(wo, h), 0.0);
    let lambda_o = lambda_ggx(wo, l.alpha);
    let d = d_ggx(h, l.alpha);
    let g2 = 1.0 / (1.0 + lambda_o + lambda_ggx(wi, l.alpha));
    let spec = schlick(l.f0, cos_h) * l.compensation * (d * g2 / (4.0 * wo.z));
    let diffuse = l.diffuse * (INV_PI * wi.z);
    var value = spec + diffuse;
    var pdf = l.weights.y * d / ((1.0 + lambda_o) * 4.0 * wo.z) + l.weights.z * wi.z * INV_PI;
    if l.coat > 0.0 {
        let lc = lambda_ggx(wo, l.coat_alpha);
        let dc = d_ggx(h, l.coat_alpha);
        let fc = schlick(vec3<f32>(0.04), cos_h).x;
        let gc = 1.0 / (1.0 + lc + lambda_ggx(wi, l.coat_alpha));
        value = value * (1.0 - l.coat_reflect) + vec3<f32>(l.coat * fc * dc * gc / (4.0 * wo.z));
        pdf += l.weights.x * dc / ((1.0 + lc) * 4.0 * wo.z);
    }
    return vec4<f32>(value, pdf);
}

fn cosine_sample(u: vec2<f32>) -> vec3<f32> {
    let r = sqrt(u.x);
    let phi = 2.0 * PI * u.y;
    return vec3<f32>(r * cos(phi), r * sin(phi), sqrt(max(1.0 - u.x, 0.0)));
}

fn sample_lobes(l: Lobes, wo: vec3<f32>) -> vec3<f32> {
    let r = rand();
    let u = rand2();
    if r < l.weights.x {
        return reflect(-wo, sample_vndf(wo, l.coat_alpha, u));
    }
    if r < l.weights.x + l.weights.y {
        return reflect(-wo, sample_vndf(wo, l.alpha, u));
    }
    return cosine_sample(u);
}

// ---- lights ---------------------------------------------------------------

fn power_heuristic(a: f32, b: f32) -> f32 {
    let a2 = a * a;
    return a2 / max(a2 + b * b, 1e-20);
}

fn cone_sample(axis: vec3<f32>, one_minus_cos_max: f32, u: vec2<f32>) -> vec3<f32> {
    let cos_theta = 1.0 - u.x * one_minus_cos_max;
    let sin_theta = sqrt(max(1.0 - cos_theta * cos_theta, 0.0));
    let phi = 2.0 * PI * u.y;
    return basis(axis) * vec3<f32>(sin_theta * cos(phi), sin_theta * sin(phi), cos_theta);
}

fn range_window(distance: f32, range: f32) -> f32 {
    if range <= 0.0 {
        return 1.0;
    }
    let r = distance / range;
    let w = clamp(1.0 - r * r * r * r, 0.0, 1.0);
    return w * w;
}

fn light_importance(i: u32, x: vec3<f32>) -> f32 {
    let light = lights[i];
    let d = light.position.xyz - x;
    let d2 = max(dot(d, d), max(light.position.w * light.position.w, 1e-4));
    return luminance(light.color.rgb) * range_window(sqrt(d2), light.color.w) / d2;
}

fn light_total(x: vec3<f32>) -> f32 {
    var total = 0.0;
    for (var i = 0u; i < p.counts.x; i++) {
        total += light_importance(i, x);
    }
    return total;
}

// Solid angle of a sphere light seen from x, or 0 from inside it.
fn sphere_cone(i: u32, x: vec3<f32>) -> vec2<f32> {
    let light = lights[i];
    let d = light.position.xyz - x;
    let d2 = dot(d, d);
    let r2 = light.position.w * light.position.w;
    if d2 <= r2 {
        return vec2<f32>(0.0);
    }
    let sin2 = r2 / d2;
    let cos_max = sqrt(1.0 - sin2);
    let one_minus = sin2 / (1.0 + cos_max);
    return vec2<f32>(one_minus, 2.0 * PI * one_minus);
}

struct LightSample {
    direction: vec3<f32>,
    distance: f32,
    radiance: vec3<f32>, // already divided by the pdf
    pdf: f32,            // 0 for lights a BSDF ray cannot hit
};

fn no_light() -> LightSample {
    return LightSample(vec3<f32>(0.0, 1.0, 0.0), 0.0, vec3<f32>(0.0), 0.0);
}

fn sample_sun() -> LightSample {
    if p.sun_irradiance.w < 0.5 {
        return no_light();
    }
    let one_minus = 1.0 - p.sun_direction.w;
    let omega = 2.0 * PI * one_minus;
    let direction = cone_sample(p.sun_direction.xyz, one_minus, rand2());
    return LightSample(direction, INF, p.sun_irradiance.rgb, 1.0 / omega);
}

fn sample_point(x: vec3<f32>) -> LightSample {
    let total = light_total(x);
    if total <= 0.0 {
        return no_light();
    }
    var pick = rand() * total;
    var i = 0u;
    var weight = 0.0;
    for (var k = 0u; k < p.counts.x; k++) {
        weight = light_importance(k, x);
        i = k;
        pick -= weight;
        if pick <= 0.0 && weight > 0.0 {
            break;
        }
    }
    if weight <= 0.0 {
        return no_light();
    }
    let chance = weight / total;
    let light = lights[i];
    let to = light.position.xyz - x;
    let distance = length(to);
    let window = range_window(distance, light.color.w);
    let cone = sphere_cone(i, x);
    if cone.y <= 0.0 {
        // A point, or we are inside the lamp.
        let radiance = light.color.rgb * window / (max(distance * distance, 1e-6) * chance);
        return LightSample(to / max(distance, 1e-6), distance, radiance, 0.0);
    }
    let direction = cone_sample(to / distance, cone.x, rand2());
    let radius = light.position.w;
    let b = dot(to, direction);
    let edge = b - sqrt(max(radius * radius - (distance * distance - b * b), 0.0));
    let radiance = light.color.rgb * window / (PI * radius * radius) * (cone.y / chance);
    return LightSample(direction, edge, radiance, chance / cone.y);
}

fn emission_of(material: u32, position: vec3<f32>) -> vec3<f32> {
    let m = materials[material];
    return checker(m.base.rgb, position, m.extra.y) * m.params.w;
}

// Probability density per area of picking a point on an emitter.
fn emitter_density(material: u32) -> f32 {
    let m = materials[material];
    return luminance(m.base.rgb) * m.params.w / max(p.misc.y, 1e-20);
}

fn sample_emitter(x: vec3<f32>) -> LightSample {
    let count = p.counts.y;
    if count == 0u {
        return no_light();
    }
    let r = rand();
    var low = 0u;
    var high = count - 1u;
    while low < high {
        let mid = (low + high) / 2u;
        if emitters[mid].cdf < r {
            low = mid + 1u;
        } else {
            high = mid;
        }
    }
    let e = emitters[low];
    let u = rand2();
    let su = sqrt(u.x);
    let point = e.v0 + e.e1 * (1.0 - su) + e.e2 * (u.y * su);
    let to = point - x;
    let d2 = dot(to, to);
    let distance = sqrt(d2);
    let direction = to / max(distance, 1e-8);
    let cos_light = abs(dot(normalize(cross(e.e1, e.e2)), direction));
    if cos_light < 1e-6 || d2 < 1e-10 {
        return no_light();
    }
    let pdf = emitter_density(e.material) * d2 / cos_light;
    if pdf <= 0.0 {
        return no_light();
    }
    return LightSample(direction, distance * 0.999, emission_of(e.material, point) / pdf, pdf);
}

// ---- media ----------------------------------------------------------------

// The part of a ray inside the fog box.
fn fog_span(origin: vec3<f32>, direction: vec3<f32>, t_max: f32) -> vec2<f32> {
    let inverse = safe_inverse(direction);
    let t0 = (p.fog_min.xyz - origin) * inverse;
    let t1 = (p.fog_max.xyz - origin) * inverse;
    let near = min(t0, t1);
    let far = max(t0, t1);
    let enter = max(max(near.x, near.y), max(near.z, 0.0));
    let leave = min(min(far.x, far.y), min(far.z, t_max));
    return vec2<f32>(enter, max(leave, enter));
}

fn fog_transmittance(origin: vec3<f32>, direction: vec3<f32>, t_max: f32) -> f32 {
    if p.fog_min.w <= 0.0 {
        return 1.0;
    }
    let span = fog_span(origin, direction, t_max);
    return exp(-p.fog_min.w * (span.y - span.x));
}

// Henyey-Greenstein, equal to its own sampling density.
fn phase(cos_theta: f32) -> f32 {
    let g = p.fog_max.w;
    let k = 1.0 + g * g - 2.0 * g * cos_theta;
    return (1.0 - g * g) / (4.0 * PI * k * sqrt(k));
}

fn sample_phase(forward: vec3<f32>) -> vec3<f32> {
    let g = p.fog_max.w;
    let u = rand2();
    var cos_theta = 1.0 - 2.0 * u.x;
    if abs(g) > 1e-3 {
        let s = (1.0 - g * g) / (1.0 - g + 2.0 * g * u.x);
        cos_theta = (1.0 + g * g - s * s) / (2.0 * g);
    }
    let sin_theta = sqrt(max(1.0 - cos_theta * cos_theta, 0.0));
    let phi = 2.0 * PI * u.y;
    return basis(forward) * vec3<f32>(sin_theta * cos(phi), sin_theta * sin(phi), cos_theta);
}

// How much light gets from x along a direction. Without caustics, glass lets
// shadow rays straight through, tinted, so panes and bottles look right.
fn visibility(origin: vec3<f32>, direction: vec3<f32>, distance: f32) -> vec3<f32> {
    // Caustics need true occlusion: then the first surface of any kind blocks.
    let blocked_by_any = flag(FLAG_CAUSTICS);
    var x = origin;
    var left = distance;
    var through = vec3<f32>(fog_transmittance(origin, direction, distance));
    for (var i = 0u; i < 8u; i++) {
        let hit = intersect(x, direction, left, blocked_by_any);
        if hit.instance == NONE {
            return through;
        }
        if blocked_by_any {
            break;
        }
        let s = surface_at(hit, x, direction);
        let m = materials[s.material];
        let transmission = m.params.y * (1.0 - m.base.w);
        if transmission <= 0.0 {
            return vec3<f32>(0.0);
        }
        let fresnel = fresnel_dielectric(abs(dot(s.normal, direction)), m.params.z);
        through *= transmission * (1.0 - fresnel) * sqrt(s.color);
        x = offset_ray(s.position, -s.geometric);
        left -= hit.t;
    }
    return vec3<f32>(0.0);
}

// ---- sky ------------------------------------------------------------------

fn sky(direction: vec3<f32>, camera: bool) -> vec3<f32> {
    if flag(FLAG_UNIFORM_SKY) {
        return p.sky_horizon.rgb;
    }
    var color: vec3<f32>;
    if direction.y >= 0.0 {
        color = mix(p.sky_horizon.rgb, p.sky_top.rgb, pow(direction.y, 0.6));
    } else {
        let ground = p.sky_horizon.rgb * 0.35;
        color = mix(p.sky_horizon.rgb, ground, clamp(-direction.y * 4.0, 0.0, 1.0));
    }
    if camera {
        return color;
    }
    // A neutral fill keeps shadowed sides readable under dark skies.
    let fill = p.sky_horizon.w * 0.14 * (0.6 + 0.4 * direction.y);
    return (color + vec3<f32>(fill)) * p.sky_top.w;
}

// ---- integrator -----------------------------------------------------------

fn limit(c: vec3<f32>) -> vec3<f32> {
    let top = p.misc.x;
    let l = luminance(c);
    if top > 0.0 && l > top {
        return c * (top / l);
    }
    return c;
}

// The GGX alpha floor after scattering with this density: wide lobes (low pdf)
// soften what follows, mirrors do not.
fn soften(pdf: f32) -> f32 {
    if flag(FLAG_CAUSTICS) {
        return 0.0;
    }
    return sqrt(max(1.0 - pdf, 0.0)) * 0.3;
}

// Direct light at a surface point, or in fog, weighted against BSDF sampling.
// `p.size.w` is 3; being a uniform stops shader compilers from unrolling the
// loop and copying the ray traversal three times.
fn direct(x: vec3<f32>, geometric: vec3<f32>, l: Lobes, frame: mat3x3<f32>, wo: vec3<f32>, opaque: f32, fog: bool) -> vec3<f32> {
    var total = vec3<f32>(0.0);
    for (var k = 0u; k < p.size.w; k++) {
        var light: LightSample;
        if k == 0u {
            light = sample_sun();
        } else if k == 1u {
            light = sample_point(x);
        } else {
            light = sample_emitter(x);
        }
        if all(light.radiance <= vec3<f32>(0.0)) {
            continue;
        }
        var value: vec3<f32>;
        var pdf: f32;
        if fog {
            // `wo` is the direction the light arrives from, in world space.
            pdf = phase(dot(wo, light.direction));
            value = vec3<f32>(pdf);
        } else {
            if dot(light.direction, geometric) <= 0.0 {
                continue;
            }
            let f = evaluate(l, wo, light.direction * frame);
            value = f.rgb * opaque;
            pdf = f.w * opaque;
        }
        if all(value <= vec3<f32>(0.0)) {
            continue;
        }
        var w = 1.0;
        if light.pdf > 0.0 {
            w = power_heuristic(light.pdf, pdf);
        }
        total += value * light.radiance * visibility(x, light.direction, light.distance) * w;
    }
    return total;
}

fn camera_ray(pixel: vec2<u32>, sample: u32) -> array<vec3<f32>, 2> {
    let size = vec2<f32>(p.size.xy);
    // A low discrepancy sequence, shifted per pixel, covers each pixel evenly.
    let shift = vec2<f32>(f32(pcg(pixel.x + 4099u * pixel.y) >> 8u), f32(pcg(pixel.y + 8191u * pixel.x) >> 8u)) / 16777216.0;
    let jitter = fract(shift + f32(sample) * vec2<f32>(0.7548776662, 0.5698402909));
    let uv = (vec2<f32>(pixel) + jitter) / size;
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    var direction = normalize(p.forward.xyz + p.right.xyz * (ndc.x * p.up.w * p.forward.w)
        + p.up.xyz * (ndc.y * p.up.w));
    var origin = p.eye.xyz;
    let lens = p.eye.w;
    if lens > 0.0 {
        let focus = origin + direction * (p.right.w / max(dot(direction, p.forward.xyz), 1e-3));
        let r = sqrt(rand()) * lens;
        let phi = 2.0 * PI * rand();
        origin += p.right.xyz * (r * cos(phi)) + p.up.xyz * (r * sin(phi));
        direction = normalize(focus - origin);
    }
    return array<vec3<f32>, 2>(origin, direction);
}

// Mirrors and clear glass have no look of their own: the denoiser is guided
// by what is seen in them.
fn shiny(material: Material) -> bool {
    let transmission = material.params.y * (1.0 - material.base.w);
    return material.params.x < 0.1 && (material.base.w > 0.5 || transmission > 0.5);
}

fn guide_albedo(s: Surface, material: Material) -> vec3<f32> {
    let transmission = material.params.y * (1.0 - material.base.w);
    return mix(s.color, vec3<f32>(1.0), transmission);
}

struct PathResult {
    radiance: vec3<f32>,
    albedo: vec3<f32>,
    normal: vec3<f32>,
    depth: f32,
};

fn trace_path(start: array<vec3<f32>, 2>) -> PathResult {
    var origin = start[0];
    var direction = start[1];
    var result = PathResult(vec3<f32>(0.0), vec3<f32>(1.0), -direction, 1e4);
    var throughput = vec3<f32>(1.0);
    var radiance = vec3<f32>(0.0);
    var specular = true;      // the last scatter could not sample lights
    var pdf = 0.0;            // of the last scattered direction
    var vertex = origin;      // where it was scattered
    var scattered = false;    // any diffuse or glossy vertex so far
    var through_glass = false; // glass crossed since the last such vertex
    var absorb = vec3<f32>(0.0);
    // Without caustics, sharp surfaces seen after a matte bounce are softened:
    // the rare paths that would otherwise find a small light make bright dots.
    var blur = 0.0;
    var have_albedo = false;
    var have_normal = false;
    let max_bounces = p.counts.w;

    for (var bounce = 0u; bounce <= max_bounces; bounce++) {
        let hit = intersect(origin, direction, INF, false);
        let camera = bounce == 0u;
        // Without caustics, light reached through glass after a rough surface
        // was already counted by the straight shadow ray at that surface.
        let counted = !flag(FLAG_CAUSTICS) && scattered && through_glass && flag(FLAG_NEE);

        // Sphere lamps have no geometry; scattered rays can still see them.
        if !camera && !counted {
            let total = select(0.0, light_total(vertex), !specular);
            for (var i = 0u; i < p.counts.x; i++) {
                let light = lights[i];
                let radius = light.position.w;
                if radius <= 0.0 {
                    continue;
                }
                let to = light.position.xyz - origin;
                let b = dot(to, direction);
                let disc = radius * radius - (dot(to, to) - b * b);
                if disc <= 0.0 {
                    continue;
                }
                let t = b - sqrt(disc);
                if t <= 0.0 || t >= hit.t {
                    continue;
                }
                let distance = length(light.position.xyz - vertex);
                let le = light.color.rgb * range_window(distance, light.color.w) / (PI * radius * radius);
                var w = 1.0;
                if !specular && flag(FLAG_NEE) {
                    let cone = sphere_cone(i, vertex);
                    let chance = light_importance(i, vertex) / max(total, 1e-20);
                    w = power_heuristic(pdf, chance / max(cone.y, 1e-20));
                }
                radiance += limit(throughput * le * w * fog_transmittance(origin, direction, t));
            }
        }

        // Fog: the ray may scatter before reaching the surface.
        var in_fog = false;
        var fog_point = vec3<f32>(0.0);
        if p.fog_min.w > 0.0 {
            // The denoiser's guides come from what is behind the fog: taken
            // where each sample scatters, they would be as noisy as the image.
            if camera {
                have_normal = true;
                have_albedo = true;
                if hit.instance != NONE {
                    let s = surface_at(hit, origin, direction);
                    let material = materials[s.material];
                    result.normal = s.normal;
                    result.depth = hit.t;
                    if !shiny(material) {
                        let clear = fog_transmittance(origin, direction, hit.t);
                        result.albedo = mix(vec3<f32>(1.0), guide_albedo(s, material), clear);
                    }
                }
            }
            let span = fog_span(origin, direction, hit.t);
            let step = -log(1.0 - rand()) / p.fog_min.w;
            if span.x + step < span.y {
                in_fog = true;
                fog_point = origin + direction * (span.x + step);
                throughput *= FOG_ALBEDO;
            }
        }

        var s: Surface;
        var material: Material;
        var frame: mat3x3<f32>;
        var wo = direction; // in fog, the direction light arrives along
        var l: Lobes;
        var transmission = 0.0;
        var opaque = 0.0;
        if !in_fog {
            if hit.instance == NONE {
                var light = sky(direction, camera);
                if !camera && !counted && p.sun_irradiance.w > 0.5 && dot(direction, p.sun_direction.xyz) >= p.sun_direction.w {
                    let omega = 2.0 * PI * (1.0 - p.sun_direction.w);
                    var w = 1.0;
                    if !specular && flag(FLAG_NEE) {
                        w = power_heuristic(pdf, 1.0 / omega);
                    }
                    light += p.sun_irradiance.rgb / omega * w;
                }
                let c = throughput * light;
                radiance += select(limit(c), c, camera);
                break;
            }

            s = surface_at(hit, origin, direction);
            material = materials[s.material];
            if !s.front && material.params.y > 0.0 {
                // Light travelled inside the glass to get here.
                throughput *= exp(-absorb * hit.t);
            }
            if !have_normal {
                result.normal = s.normal;
                result.depth = hit.t;
                have_normal = true;
            }

            let emission = material.params.w;
            if emission > 0.0 && !counted {
                var w = 1.0;
                if !specular && flag(FLAG_NEE) {
                    let cos_light = abs(dot(s.geometric, direction));
                    let light_pdf = emitter_density(s.material) * hit.t * hit.t / max(cos_light, 1e-6);
                    w = power_heuristic(pdf, light_pdf);
                }
                let c = throughput * s.color * emission * w;
                radiance += select(limit(c), c, camera);
            }

            transmission = material.params.y * (1.0 - material.base.w);
            if !have_albedo && !shiny(material) {
                result.albedo = guide_albedo(s, material);
                have_albedo = true;
            }
            if bounce == max_bounces {
                break;
            }

            frame = basis(s.normal);
            wo = -direction * frame;
            opaque = 1.0 - transmission;
            if opaque > 0.0 {
                l = lobes(s, wo, blur);
            }
        } else if bounce == max_bounces {
            break;
        }

        // One call for surfaces and fog: every call site is another copy of the
        // traversal, which some shader compilers take very long over.
        if flag(FLAG_NEE) && (in_fog || opaque > 0.0) {
            var x = fog_point;
            var geometric = vec3<f32>(0.0);
            if !in_fog {
                x = offset_ray(s.position, s.geometric);
                geometric = s.geometric;
            }
            radiance += limit(throughput * direct(x, geometric, l, frame, wo, opaque, in_fog));
        }

        if in_fog {
            let next = sample_phase(direction);
            pdf = phase(dot(direction, next));
            blur = max(blur, soften(pdf));
            specular = false;
            scattered = true;
            through_glass = false;
            vertex = fog_point;
            origin = fog_point;
            direction = next;
            continue;
        }

        var wi: vec3<f32>;
        if rand() < transmission {
            // Rough glass: reflect or refract about a visible microfacet.
            let alpha = max(max(material.params.x * material.params.x, MIN_ALPHA), blur);
            let eta = select(1.0 / material.params.z, material.params.z, s.front);
            let h = sample_vndf(wo, alpha, rand2());
            let fresnel = fresnel_dielectric(max(dot(wo, h), 0.0), eta);
            var refracted = false;
            if rand() < fresnel {
                wi = reflect(-wo, h);
                if wi.z <= 0.0 {
                    break;
                }
            } else {
                wi = refract(-wo, h, 1.0 / eta);
                if wi.z >= 0.0 {
                    break;
                }
                refracted = true;
            }
            let lo = lambda_ggx(wo, alpha);
            throughput *= (1.0 + lo) / (1.0 + lo + lambda_ggx(wi, alpha));
            specular = true;
            if refracted {
                through_glass = true;
                if s.front {
                    // The colour is reached after half a metre of glass.
                    absorb = -log(clamp(material.base.rgb, vec3<f32>(0.02), vec3<f32>(1.0))) * 2.0;
                } else {
                    absorb = vec3<f32>(0.0);
                }
            }
        } else {
            wi = sample_lobes(l, wo);
            let f = evaluate(l, wo, wi);
            if f.w <= 0.0 {
                break;
            }
            throughput *= f.rgb / f.w;
            pdf = f.w * opaque;
            blur = max(blur, soften(f.w));
            vertex = s.position;
            specular = false;
            scattered = true;
            through_glass = false;
        }

        let world = frame * wi;
        let side = select(-1.0, 1.0, dot(world, s.geometric) > 0.0);
        origin = offset_ray(s.position, s.geometric * side);
        direction = normalize(world);

        if bounce >= 3u {
            let survive = clamp(max(throughput.r, max(throughput.g, throughput.b)), 0.05, 0.95);
            if rand() > survive {
                break;
            }
            throughput /= survive;
        }
    }
    // Comparisons with NaN are false, so broken samples are dropped.
    if radiance.x >= 0.0 && radiance.y >= 0.0 && radiance.z >= 0.0 && luminance(radiance) < 1e7 {
        result.radiance = radiance;
    }
    return result;
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= p.size.x || id.y >= p.size.y {
        return;
    }
    let index = id.y * p.size.x + id.x;
    let sample = u32(accum[index].w);
    rng = pcg(id.x + pcg(id.y + pcg(sample + pcg(p.size.z))));
    let r = trace_path(camera_ray(id.xy, sample));
    let luma = luminance(r.radiance);
    accum[index] += vec4<f32>(r.radiance, 1.0);
    aux[index].albedo += vec4<f32>(r.albedo, luma * luma);
    aux[index].normal += vec4<f32>(r.normal, r.depth);
}
