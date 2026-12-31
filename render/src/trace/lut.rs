//! How much light GGX reflects in one bounce, tabulated for energy
//! compensation. Must match the sampling in `trace.wgsl`.

use glam::{Vec2, Vec3};

const SIZE: usize = 16;
const SAMPLES: u32 = 1024;
const MIN_ALPHA: f32 = 0.0004;

fn lambda(w: Vec3, a: f32) -> f32 {
    ((1.0 + a * a * (w.x * w.x + w.y * w.y) / (w.z * w.z).max(1e-12)).sqrt() - 1.0) * 0.5
}

fn sample_vndf(wo: Vec3, a: f32, u: Vec2) -> Vec3 {
    let v = Vec3::new(a * wo.x, a * wo.y, wo.z).normalize();
    let phi = std::f32::consts::TAU * u.x;
    let z = (1.0 - u.y) * (1.0 + v.z) - v.z;
    let s = (1.0 - z * z).clamp(0.0, 1.0).sqrt();
    let h = Vec3::new(s * phi.cos(), s * phi.sin(), z) + v;
    Vec3::new(a * h.x, a * h.y, h.z.max(1e-7)).normalize()
}

/// `(scale, bias)` of the Schlick F0 for one view angle and roughness.
fn integrate(cos_theta: f32, roughness: f32) -> [f32; 2] {
    let alpha = (roughness * roughness).max(MIN_ALPHA);
    let wo = Vec3::new((1.0 - cos_theta * cos_theta).sqrt(), 0.0, cos_theta);
    let (mut scale, mut bias) = (0.0, 0.0);
    for i in 0..SAMPLES {
        // Hammersley points.
        let u = Vec2::new(
            (i as f32 + 0.5) / SAMPLES as f32,
            i.reverse_bits() as f32 / 4_294_967_296.0,
        );
        let h = sample_vndf(wo, alpha, u);
        let wi = 2.0 * wo.dot(h) * h - wo;
        if wi.z <= 0.0 {
            continue;
        }
        let weight = (1.0 + lambda(wo, alpha)) / (1.0 + lambda(wo, alpha) + lambda(wi, alpha));
        let fc = (1.0 - wo.dot(h)).clamp(0.0, 1.0).powi(5);
        scale += (1.0 - fc) * weight;
        bias += fc * weight;
    }
    [scale / SAMPLES as f32, bias / SAMPLES as f32]
}

/// Indexed by `y * 16 + x` with x the cosine and y the roughness, two cells
/// to a vector.
pub fn ggx_albedo() -> [[f32; 4]; SIZE * SIZE / 2] {
    let mut table = [[0.0; 4]; SIZE * SIZE / 2];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let centre = |i: usize| (i as f32 + 0.5) / SIZE as f32;
            let [a, b] = integrate(centre(x), centre(y));
            let i = y * SIZE + x;
            table[i / 2][2 * (i % 2)] = a;
            table[i / 2][2 * (i % 2) + 1] = b;
        }
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_surfaces_reflect_everything_and_rough_ones_lose_some() {
        let [a, b] = integrate(0.9, 0.03);
        assert!((a + b - 1.0).abs() < 0.01, "{a} {b}");
        let [a, b] = integrate(0.9, 1.0);
        assert!(a + b < 0.7 && a + b > 0.2, "{}", a + b);
    }
}
