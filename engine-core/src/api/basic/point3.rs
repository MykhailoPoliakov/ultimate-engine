use super::Vector3;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Point3 {
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub const fn origin() -> Self {
        Self::new(0.0, 0.0, 0.0)
    }

    pub fn translated_by(self, offset: Vector3) -> Self {
        Self::new(self.x + offset.x, self.y + offset.y, self.z + offset.z)
    }

    pub fn vector_to(self, other: Self) -> Vector3 {
        Vector3::new(other.x - self.x, other.y - self.y, other.z - self.z)
    }

    pub fn distance(self, other: Self) -> f32 {
        self.vector_to(other).length()
    }
}

impl std::ops::Add<Vector3> for Point3 {
    type Output = Self;

    fn add(self, rhs: Vector3) -> Self::Output {
        self.translated_by(rhs)
    }
}

impl std::ops::Sub<Vector3> for Point3 {
    type Output = Self;

    fn sub(self, rhs: Vector3) -> Self::Output {
        self.translated_by(rhs.scale(-1.0))
    }
}

impl std::ops::Sub<Point3> for Point3 {
    type Output = Vector3;

    fn sub(self, rhs: Point3) -> Self::Output {
        rhs.vector_to(self)
    }
}

#[cfg(test)]
mod tests {
    use super::{Point3, Vector3};

    #[test]
    fn point_translation_and_difference_are_consistent() {
        let start = Point3::new(1.0, 2.0, 3.0);
        let end = start + Vector3::new(2.0, 0.0, -1.0);

        assert_eq!(end, Point3::new(3.0, 2.0, 2.0));
        assert_eq!(end - start, Vector3::new(2.0, 0.0, -1.0));
        assert_eq!(start.distance(end), 5.0_f32.sqrt());
    }
}
