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

- `engine-core` contains the engine's foundational API and types.
- `render` contains rendering functionality.
- `ui` contains user interface functionality.
- The root `ultimate-engine` package is the current executable.
- Add `engine-core` as a path dependency to `render` or `ui` when they start using its types.

Run the workspace tests with `cargo test --workspace`, or run the executable with
`cargo run -p ultimate-engine`.