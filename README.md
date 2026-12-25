Ultimate-engine - (blender + unreal engine 5) + can be scripted in rust + nice api + nice understandable ui

main goal is speed and intuitive & easy-to-use 

done to work with ai heavily

fast 3d models generation

- modular sturcture
- fixed core
- 2d, 3d, 4d? support
- multiple people support (one world can be simultaniuselly modified by group of people) objects will be locked if other uses it
- backend is seporate
- frontend can be used from phone
- render can be moved to backend
- frontend has no lags cos all is async or relyes on backend
- stong and super fast core
- strong physics, einshtein theory of relativity support
- deep math integration
- deep ai integration, ai api at its finest so ai see all nicely
- can be used as game engine and as blender
- also like a neovim as code editor, this as engine

## Workspace

- `engine-core` is a library with the engine's foundational API and types.
- `render` is a library that reads the current `World3` from core and draws it into an offscreen texture.
- `pc-ui` is the desktop editor executable (egui): it owns the app, runs the renderer, and shows its output in a viewport window. More windows will be added here later.

Run the workspace tests with `cargo test --workspace`, or start the editor with
`cargo run -p ultimate-engine-pc-ui`. Drag with the right mouse button in the
viewport to orbit and scroll to zoom.

The scene panel adds and selects cube placements. The inspector edits the
selected placement's position, rotation (degrees), and scale, or removes it
from the scene. Changes are currently in memory only and are lost on exit.

The core's `World3` is the whole project. It holds many objects (each with a `Mesh3`)
and many scenes; a scene only stores placements, i.e. which object sits where
(`Transform3`) in that scene. The same object can be placed many times and in many
scenes. Renderer and UI live in their respective crates.