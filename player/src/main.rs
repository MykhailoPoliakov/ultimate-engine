//! `ultimate-engine-player <project> [scene]`, the executable to ship with a game.

use std::process::ExitCode;

use ultimate_engine_core::Project;

fn play() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    // With no argument, look for a packed game next to the executable.
    let path = match args.next() {
        Some(path) => path.into(),
        None => std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_extension("ult"),
    };
    let (_, world) = Project::open(path).map_err(|e| e.to_string())?;
    let scene = match args.next() {
        Some(name) => {
            world
                .scene_named(&name)
                .ok_or_else(|| format!("no scene '{name}'"))?
                .id
        }
        None => world.default_scene().ok_or("the project has no scene")?,
    };
    ultimate_engine_player::run(world, scene)
}

fn main() -> ExitCode {
    match play() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
