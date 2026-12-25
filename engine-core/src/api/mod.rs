pub mod basic;

use basic::World3;

#[derive(Debug, Default)]
pub struct App {
    world: World3,
}

impl App {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn world(&self) -> &World3 {
        &self.world
    }

    pub fn world_mut(&mut self) -> &mut World3 {
        &mut self.world
    }
}

#[cfg(test)]
mod tests {
    use super::App;

    #[test]
    fn app_starts_with_an_empty_world() {
        let app = App::new();

        assert!(app.world().is_empty());
    }
}
