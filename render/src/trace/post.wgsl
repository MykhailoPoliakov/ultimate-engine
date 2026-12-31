// Turns accumulated samples into a picture: an edge aware a-trous denoiser
// guided by variance (after SVGF), bloom, tonemapping and dithering.

struct Post {
    size: vec4<u32>,     // width, height, filter step, denoised
    settings: vec4<f32>, // exposure, tonemap, bloom strength, unused
    blur: vec4<i32>,     // direction, and the bloom buffer's size
};

struct Aux {
    albedo: vec4<f32>,
    normal: vec4<f32>,
};

@group(0) @binding(0) var<uniform> post: Post;
@group(0) @binding(1) var<storage, read> accum: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> aux: array<Aux>;
@group(0) @binding(3) var<storage, read> source: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> result: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> glow: array<vec4<f32>>;
@group(0) @binding(6) var output: texture_storage_2d<rgba8unorm, write>;

fn luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn inside(p: vec2<i32>) -> bool {
    return p.x >= 0 && p.y >= 0 && p.x < i32(post.size.x) && p.y < i32(post.size.y);
}

fn at(p: vec2<i32>) -> u32 {
    return u32(p.y) * post.size.x + u32(p.x);
}

fn samples(i: u32) -> f32 {
    return max(accum[i].w, 1.0);
}

// Albedo is divided out so textures stay sharp while light is smoothed.
fn albedo(i: u32) -> vec3<f32> {
    return max(aux[i].albedo.rgb / samples(i), vec3<f32>(0.03));
}

fn irradiance(i: u32) -> vec3<f32> {
    return accum[i].rgb / samples(i) / albedo(i);
}

@compute @workgroup_size(8, 8)
fn prepare(@builtin(global_invocation_id) id: vec3<u32>) {
    let p = vec2<i32>(id.xy);
    if !inside(p) {
        return;
    }
    let i = at(p);
    let n = samples(i);
    let mean = accum[i].rgb / n;
    let l = luminance(mean);
    let a = max(luminance(albedo(i)), 0.03);
    // Variance of the mean, from the samples.
    var variance = max(aux[i].albedo.w / n - l * l, 0.0) / n / (a * a);
    if n < 32.0 {
        // Too few samples to trust: also look at the neighbours.
        var sum = 0.0;
        var sum2 = 0.0;
        var count = 0.0;
        for (var y = -2; y <= 2; y++) {
            for (var x = -2; x <= 2; x++) {
                let q = p + vec2<i32>(x, y);
                if inside(q) {
                    let v = luminance(irradiance(at(q)));
                    sum += v;
                    sum2 += v * v;
                    count += 1.0;
                }
            }
        }
        let spatial = max(sum2 / count - (sum / count) * (sum / count), 0.0);
        variance = max(variance, spatial * (4.0 / max(n, 4.0)));
    }
    result[i] = vec4<f32>(irradiance(i), variance);
}

@compute @workgroup_size(8, 8)
fn filter_step(@builtin(global_invocation_id) id: vec3<u32>) {
    let p = vec2<i32>(id.xy);
    if !inside(p) {
        return;
    }
    let i = at(p);
    let centre = source[i];
    var smoothed = 0.0;
    var total = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let q = p + vec2<i32>(x, y);
            if inside(q) {
                let w = (2.0 - f32(abs(x))) * (2.0 - f32(abs(y)));
                smoothed += source[at(q)].w * w;
                total += w;
            }
        }
    }
    let sigma = 4.0 * sqrt(max(smoothed / total, 0.0)) + 1e-4;
    let normal = normalize(aux[i].normal.xyz + vec3<f32>(0.0, 1e-6, 0.0));
    let depth = aux[i].normal.w / samples(i);
    let l = luminance(centre.rgb);
    let step = i32(post.size.z);
    let kernel = array<f32, 3>(0.375, 0.25, 0.0625);
    var color = vec3<f32>(0.0);
    var variance = 0.0;
    var weights = 0.0;
    for (var y = -2; y <= 2; y++) {
        for (var x = -2; x <= 2; x++) {
            let q = p + vec2<i32>(x, y) * step;
            if !inside(q) {
                continue;
            }
            let j = at(q);
            let c = source[j];
            let n = normalize(aux[j].normal.xyz + vec3<f32>(0.0, 1e-6, 0.0));
            let z = aux[j].normal.w / samples(j);
            let w_normal = pow(max(dot(normal, n), 0.0), 64.0);
            let spread = 0.01 * depth * length(vec2<f32>(f32(x), f32(y))) * f32(step) + 1e-3;
            let w_depth = exp(-abs(depth - z) / spread);
            let w_color = exp(-abs(l - luminance(c.rgb)) / sigma);
            let w = kernel[abs(x)] * kernel[abs(y)] * w_normal * w_depth * w_color;
            color += c.rgb * w;
            variance += c.w * w * w;
            weights += w;
        }
    }
    if weights > 1e-6 {
        result[i] = vec4<f32>(color / weights, variance / (weights * weights));
    } else {
        result[i] = centre;
    }
}

@compute @workgroup_size(8, 8)
fn compose(@builtin(global_invocation_id) id: vec3<u32>) {
    let p = vec2<i32>(id.xy);
    if !inside(p) {
        return;
    }
    let i = at(p);
    var color = accum[i].rgb / samples(i);
    if post.size.w == 1u {
        color = source[i].rgb * albedo(i);
    }
    result[i] = vec4<f32>(color, 1.0);
}

// Quarter resolution bright parts for the bloom.
@compute @workgroup_size(8, 8)
fn bright(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = vec2<u32>(u32(post.blur.z), u32(post.blur.w));
    if id.x >= size.x || id.y >= size.y {
        return;
    }
    var sum = vec3<f32>(0.0);
    var count = 0.0;
    for (var y = 0u; y < 4u; y++) {
        for (var x = 0u; x < 4u; x++) {
            let q = vec2<i32>(id.xy * 4u + vec2<u32>(x, y));
            if inside(q) {
                sum += source[at(q)].rgb;
                count += 1.0;
            }
        }
    }
    let c = sum / max(count, 1.0) * exp2(post.settings.x);
    let excess = max(luminance(c) - 1.0, 0.0);
    result[id.y * size.x + id.x] = vec4<f32>(c * (excess / max(luminance(c), 1e-4)), 1.0);
}

@compute @workgroup_size(8, 8)
fn blur(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = vec2<i32>(post.blur.z, post.blur.w);
    let p = vec2<i32>(id.xy);
    if p.x >= size.x || p.y >= size.y {
        return;
    }
    var sum = vec3<f32>(0.0);
    var weights = 0.0;
    for (var k = -12; k <= 12; k++) {
        let q = clamp(p + post.blur.xy * k, vec2<i32>(0), size - vec2<i32>(1));
        let w = exp(-f32(k * k) / 50.0);
        sum += source[u32(q.y * size.x + q.x)].rgb * w;
        weights += w;
    }
    result[u32(p.y * size.x + p.x)] = vec4<f32>(sum / weights, 1.0);
}

fn glow_at(p: vec2<i32>) -> vec3<f32> {
    let size = vec2<i32>(post.blur.z, post.blur.w);
    let f = (vec2<f32>(p) + 0.5) / 4.0 - 0.5;
    let base = vec2<i32>(floor(f));
    let t = fract(f);
    var c: array<vec3<f32>, 4>;
    for (var k = 0; k < 4; k++) {
        let q = clamp(base + vec2<i32>(k & 1, k >> 1), vec2<i32>(0), size - vec2<i32>(1));
        c[k] = glow[u32(q.y * size.x + q.x)].rgb;
    }
    return mix(mix(c[0], c[1], t.x), mix(c[2], c[3], t.x), t.y);
}

fn aces(x: vec3<f32>) -> vec3<f32> {
    let v = (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
    return clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
}

// AgX (Troy Sobotka) with Benjamin Wrensch's polynomial and a punchy look.
fn agx(x: vec3<f32>) -> vec3<f32> {
    let inset = mat3x3<f32>(
        0.842479062253094, 0.0423282422610123, 0.0423756549057051,
        0.0784335999999992, 0.878468636469772, 0.0784336,
        0.0792237451477643, 0.0791661274605434, 0.879142973793104,
    );
    let outset = mat3x3<f32>(
        1.19687900512017, -0.0528968517574562, -0.0529716355144438,
        -0.0980208811401368, 1.15190312639708, -0.0980434501171241,
        -0.0990297440797205, -0.0989611768448433, 1.15107367264116,
    );
    let low = -12.47393;
    let high = 4.026069;
    var v = inset * x;
    v = clamp(log2(max(v, vec3<f32>(1e-10))), vec3<f32>(low), vec3<f32>(high));
    v = (v - vec3<f32>(low)) / (high - low);
    let v2 = v * v;
    let v4 = v2 * v2;
    v = 15.5 * v4 * v2 - 40.14 * v4 * v + 31.96 * v4 - 6.868 * v2 * v + 0.4298 * v2 + 0.1191 * v - vec3<f32>(0.00232);
    v = pow(max(v, vec3<f32>(0.0)), vec3<f32>(1.3));
    let l = luminance(v);
    v = vec3<f32>(l) + 1.35 * (v - vec3<f32>(l));
    v = outset * v;
    return clamp(pow(max(v, vec3<f32>(0.0)), vec3<f32>(2.2)), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn encode_srgb(c: vec3<f32>) -> vec3<f32> {
    let low = c * 12.92;
    let high = 1.055 * pow(max(c, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    return select(high, low, c <= vec3<f32>(0.0031308));
}

fn hash(v: u32) -> f32 {
    var x = v * 747796405u + 2891336453u;
    x = ((x >> ((x >> 28u) + 4u)) ^ x) * 277803737u;
    return f32((x >> 22u) ^ x) / 4294967296.0;
}

@compute @workgroup_size(8, 8)
fn resolve(@builtin(global_invocation_id) id: vec3<u32>) {
    let p = vec2<i32>(id.xy);
    if !inside(p) {
        return;
    }
    let i = at(p);
    var color = source[i].rgb * exp2(post.settings.x);
    if post.settings.z > 0.0 {
        color += glow_at(p) * post.settings.z;
    }
    if post.settings.y > 1.5 {
        color = agx(color);
    } else if post.settings.y > 0.5 {
        color = aces(color);
    }
    let encoded = encode_srgb(clamp(color, vec3<f32>(0.0), vec3<f32>(1.0)));
    // Triangular dither hides banding in smooth gradients.
    let noise = (hash(i * 2u) + hash(i * 2u + 1u) - 1.0) / 255.0;
    textureStore(output, p, vec4<f32>(encoded + vec3<f32>(noise), 1.0));
}
