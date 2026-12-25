use super::{Point3, Vector3};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform3 {
    pub position: Point3,
    /// Euler rotation angles in radians.
    pub rotation: Vector3,
    pub scale: Vector3,
}

impl Transform3 {
    pub const fn new(position: Point3, rotation: Vector3, scale: Vector3) -> Self {
        Self {
            position,
            rotation,
            scale,
        }
    }

    pub const fn identity() -> Self {
        Self::new(
            Point3::origin(),
            Vector3::zero(),
            Vector3::new(1.0, 1.0, 1.0),
        )
    }

    pub fn translate(&mut self, offset: Vector3) {
        self.position = self.position.translated_by(offset);
    }
}

impl Default for Transform3 {
    fn default() -> Self {
        Self::identity()
    }
}

#[cfg(test)]
mod tests {
    use super::{Point3, Transform3, Vector3};

    #[test]
    fn default_transform_is_identity() {
        assert_eq!(
            Transform3::default(),
            Transform3::new(
                Point3::origin(),
                Vector3::zero(),
                Vector3::new(1.0, 1.0, 1.0),
            )
        );
    }
}
