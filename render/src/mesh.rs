use glam::Vec3;
use ultimate_engine_core::api::basic::Mesh3;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    position: [f32; 3],
    normal: [f32; 3],
}

/// Expands an indexed mesh into flat-shaded triangles (one normal per face).
pub fn flat_shaded_vertices(mesh: &Mesh3) -> Vec<Vertex> {
    let position = |i: u32| {
        let p = mesh.positions()[i as usize];
        Vec3::new(p.x, p.y, p.z)
    };
    mesh.indices()
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|tri| {
            let [a, b, c] = tri.map(position);
            let normal = (b - a).cross(c - a).normalize_or_zero();
            [a, b, c].map(|p| Vertex {
                position: p.to_array(),
                normal: normal.to_array(),
            })
        })
        .collect()
}
