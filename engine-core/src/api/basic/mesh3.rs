use std::fmt;

use super::Point3;

/// Triangle mesh: vertex positions plus counter-clockwise triangle indices.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Mesh3 {
    positions: Vec<Point3>,
    indices: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeshError {
    IndexCountNotMultipleOfThree,
    IndexOutOfRange { index: u32, vertex_count: usize },
}

impl fmt::Display for MeshError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IndexCountNotMultipleOfThree => {
                formatter.write_str("mesh index count must be a multiple of three")
            }
            Self::IndexOutOfRange { index, vertex_count } => write!(
                formatter,
                "mesh index {index} is out of range for {vertex_count} vertices"
            ),
        }
    }
}

impl std::error::Error for MeshError {}

impl Mesh3 {
    pub fn new(positions: Vec<Point3>, indices: Vec<u32>) -> Result<Self, MeshError> {
        if !indices.len().is_multiple_of(3) {
            return Err(MeshError::IndexCountNotMultipleOfThree);
        }
        if let Some(&index) = indices.iter().find(|&&i| i as usize >= positions.len()) {
            return Err(MeshError::IndexOutOfRange {
                index,
                vertex_count: positions.len(),
            });
        }
        Ok(Self { positions, indices })
    }

    /// Unit cube centered at the origin.
    pub fn cube() -> Self {
        let p = |x: f32, y: f32, z: f32| Point3::new(x * 0.5, y * 0.5, z * 0.5);
        Self {
            positions: vec![
                p(-1., -1., -1.),
                p(1., -1., -1.),
                p(1., 1., -1.),
                p(-1., 1., -1.),
                p(-1., -1., 1.),
                p(1., -1., 1.),
                p(1., 1., 1.),
                p(-1., 1., 1.),
            ],
            indices: vec![
                4, 5, 6, 4, 6, 7, // +Z
                1, 0, 3, 1, 3, 2, // -Z
                5, 1, 2, 5, 2, 6, // +X
                0, 4, 7, 0, 7, 3, // -X
                3, 7, 6, 3, 6, 2, // +Y
                0, 1, 5, 0, 5, 4, // -Y
            ],
        }
    }

    pub fn positions(&self) -> &[Point3] {
        &self.positions
    }

    pub fn indices(&self) -> &[u32] {
        &self.indices
    }

    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }
}

#[cfg(test)]
mod tests {
    use super::{Mesh3, MeshError, Point3};

    #[test]
    fn cube_triangles_face_outward() {
        let cube = Mesh3::cube();
        assert_eq!(cube.triangle_count(), 12);
        for tri in cube.indices().chunks(3) {
            let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| cube.positions()[i as usize]);
            let normal = (b - a).cross(c - a);
            let center = Point3::new(
                (a.x + b.x + c.x) / 3.0,
                (a.y + b.y + c.y) / 3.0,
                (a.z + b.z + c.z) / 3.0,
            );
            assert!(normal.x * center.x + normal.y * center.y + normal.z * center.z > 0.0);
        }
    }

    #[test]
    fn rejects_invalid_indices() {
        let positions = vec![Point3::origin(); 3];
        assert_eq!(
            Mesh3::new(positions.clone(), vec![0, 1]),
            Err(MeshError::IndexCountNotMultipleOfThree)
        );
        assert_eq!(
            Mesh3::new(positions, vec![0, 1, 3]),
            Err(MeshError::IndexOutOfRange { index: 3, vertex_count: 3 })
        );
    }
}
