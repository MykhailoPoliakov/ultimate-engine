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

## Quick start

```sh
cargo run -p ultimate-engine-pc-ui                        # the editor
cargo run -p ultimate-engine-pc-ui -- examples/platformer.ues
cargo install --path cli                                  # installs the `ult` tool
ult new game.ult
ult run game.ult examples/platformer.ues
ult play game.ult                                         # WASD / arrows, space, R restarts
ult render game.ult -o shot.png                           # add --time 1.5 for an animation frame
ult render game.ult --mode path --size 1920x1080 -o final.png   # ray traced
ult export game.ult game.glb                              # for Blender, Unreal, the web
ult import game.ult chair.glb                             # .glb or .obj
```

Rust 1.92 or newer and a GPU with Vulkan, DirectX 12 or Metal are required.
The first build also compiles Lua from source, which needs a C compiler
(on Windows the Visual Studio build tools).

## Ray traced rendering

![Path traced still life: glass, mirror, gold, car paint and soft shadows](docs/pathtraced.png)

`examples/pathtraced.ues`, 1280×720, 512 samples: 54 s on a GTX 1660 Super.

A GPU path tracer written for this engine. It runs as compute shaders over its
own two level BVH, so it needs no ray tracing hardware.

- **Light:** global illumination, reflections, soft shadows from sun size and
  lamp radius, glowing objects as area lights, fog with light shafts.
- **Materials:** metal and plastic (GGX with energy compensation), glass with
  refraction, roughness and colour absorption, clear coat.
- **Camera:** depth of field (`aperture=`, `focus=`), motion blur for
  animations.
- **Picture:** edge aware denoiser, bloom, ACES, AgX or linear tone mapping,
  PNG, animated PNG or HDR output.

**In the editor:** choose **Path traced** in the view menu to see the picture
refine while you model (half resolution while you move, full when you stop).
Press **F12** or **Render** for a final picture up to 4K; it renders in the
background with progress and cancel, then **Save** as PNG or HDR.

**From the command line:**

```sh
ult render game.ult --mode path --samples 256 --bloom 0.3 --tonemap agx -o final.png
ult render game.ult --mode path --frames 48 --fps 24 --orbit 360 --blur 0.5 -o turn.png
ult render game.ult --mode path -o light.hdr
```

It uses the scene camera, or `--from iso|persp|front|...`. Other options:
`--exposure`, `--bounces`, `--clamp`, `--denoise off`, `--caustics on`.

In the scene language:

```text
sphere ball r=0.5 mat=glass          # also frosted, diamond, mirror, carpaint
box vase color=#4080ff glass=0.8 ior=1.45
box car color=#c01020 rough=0.3 coat=1
light sun dir=-1,-2,-1 size=4        # sun diameter in degrees: softer shadows
light lamp type=point at=0,3,0 size=0.3
camera cam at=3,2,5 look=0,0.5,0 aperture=0.05 focus=5
env fog=0.02
```

Without `caustics`, light through glass makes simple tinted shadows and sharp
surfaces seen after a matte bounce are slightly softened, which keeps renders
clean with few samples. With `caustics on` light transport is physical, but
needs many more samples. On GPUs without Vulkan (DirectX 12 only) the first
path traced picture takes about 15 s to prepare.

## Physics

![Physics playground, path traced: cloth, wrecking ball, water, jelly, flag and breaking glass](docs/physics.png)

`examples/physics.ues` after 1.6 s, path traced. Open it in the editor
(**File > Examples > Physics playground**) and press **F5**.

| What | How |
| --- | --- |
| Rigid bodies | `body=dynamic mass= bounce= friction=` (meshes are solid by default) |
| Joints | `joint=hinge\|slider\|ball\|fixed\|rope\|spring to=node anchor= axis= limits= motor=` |
| Cloth | `body=cloth pin=top\|left\|corners\|edges stiffness= tear=` |
| Jelly | `body=soft stiffness=` (keeps its volume and wobbles) |
| Ropes | a `tube` with `body=rope pin=ends` |
| Liquids | `body=fluid` fills the shape; light things float |
| Shattering | `breaks=4` breaks when hit faster than 4 m/s |
| Particles | `emit=80 life= speed= spread= particle= weight=` |
| Wind | `env wind=2,0,1` pushes cloth and particles |

```sh
ult sim game.ult 3                              # play headless and report what happened
ult render game.ult --sim 2 -o shot.png         # picture after 2 s of physics
ult render game.ult --mode physics --sim 1      # colliders, joints and contacts
ult render game.ult --mode path --sim 0 --frames 72 --fps 24 -o fall.png   # physics video
ult do game.ult settle 3                        # keep where things came to rest
```

- **Settle** works like applying a simulation in Blender: drop or drape things
  (a tablecloth, scattered books), and the result becomes the model, undoable.
- **In the editor** the **Physics** box outlines colliders, joints and soft body
  meshes; **Add > Physics** has ready-made cloth, jelly, water and more.
- **AI agents** get `help physics`, and `view` takes `"sim": 2` or
  `"mode": "physics"`.

Rigid bodies, joints, cloth, jelly and ropes are [Rapier](https://rapier.rs);
liquids are a position based fluid solver written for this engine, coupled
both ways with rigid bodies. Simulations are the same every run. On a 12 core
PC each kind simulates faster than real time on its own; a heavy scene such
as the whole playground can play in slight slow motion rather than drop
frames.

## The editor

- **Viewport:** left click selects (click again to reach a part), right drag
  orbits, middle drag pans, wheel zooms, `F` focuses, `1` `3` `7` look from the
  front, side and top.
- **Tools:** `Q` select, `W` move, `E` rotate, `R` scale. Hold `Ctrl` to snap.
- **View modes:** shaded, wireframe, normals, object colours and path traced;
  `F12` renders a final picture.
- **Edit:** `Ctrl+Z` / `Ctrl+Y`, `Ctrl+D` duplicate, `Ctrl+G` group, `Del`.
  Everything, including AI changes, is undoable.
- **Panels:** scene hierarchy (drag to reparent) with shared objects, materials
  and code; inspector with shape parameters, modifiers, materials, physics and
  behaviors; bottom panel with a command console, timeline, AI, team, code
  editor and help.
- **Add menu:** primitives, curves, sculpt blobs, lights, cameras and ready made
  models (table, chair, house, tree, car, ...).
- **Files:** `File > Import model` and `Export scene` for glTF and OBJ;
  `File > Examples` opens ready scenes.
- **Play (`F5`):** runs the scene as a game on a copy; `Esc` stops.

## Animation

Open the Timeline tab, select an object and press `⏺ Add key` (or `K` over the
viewport). Scrub to another time, add a key or just move the object: while the
timeline is open, moving an animated object keys it. `▶` previews; previewing
never changes the project. Each clip loops, plays once or ping-pongs, with
eased or linear timing.

The same in the scene language:

```text
key hinge 0 rot=0
key hinge 1.5 rot=-105 pingpong
```

Animations play in games and export to glTF.

## Modelling

Shapes keep their parameters and are tessellated on demand (more detail up
close): box (with bevel), sphere, cylinder/cone, capsule, torus, plane, wedge,
lathe, extrude, tube, Bezier surface and SDF blobs that merge and carve. A
non-destructive modifier stack adds Catmull-Clark subdivision, mirror, array,
twist, taper, noise, inset and extrude.

## Games

Meshes are solid by default. Behaviors make a game without code: `player`,
`collect`, `hazard`, `goal`, `move`, `spin`, `patrol`, `chase`, `follow`,
`lookat`, plus sandboxed Lua scripts. Physics is Rapier.

```sh
ult sim game.ult 2:right 0.5:right+jump 1          # playtest without a window
ultimate-engine-player game.ult                    # the player to ship a game with (cargo install --path player)
```

## The scene language

One line per object. It is what the console, `ult` and AI agents all use; run
`help` for the reference and `defs` for generators.

```text
room r w=7 d=6 floor=darkwood
table dining w=2.4 d=1.1
for i 3
  chair a_$i at={-0.75+i*0.75},0,-0.8
end
lamp l at=-2.9,0,-2.3
ls
```

Scripts are atomic and one undo step. `export` turns any scene back into script.

## AI

- **MCP server:** `ult mcp game.ult` gives any MCP client four small tools
  (`run`, `view`, `open`, `save`). `view` with `"mode": "path"` shows the agent a
  ray traced picture. Changes are saved as they happen, and an open
  editor reloads them live. Example VS Code `.vscode/mcp.json`:

  ```json
  { "servers": { "ultimate-engine": { "type": "stdio", "command": "ult", "args": ["mcp", "game.ult"] } } }
  ```

- **Built in assistant:** set `UE_AI_BASE_URL` (any OpenAI compatible server,
  such as Ollama at `http://localhost:11434/v1`), `UE_AI_MODEL` and, if needed,
  `UE_AI_API_KEY`; then use the editor's AI tab or `ult ask game.ult "add a
  reading corner"`. Nothing is sent anywhere unless these are set. Without an
  API, "Copy for any chat AI" and pasting the reply works too.

It is built to spend few tokens: a 247 node village is about 4,400 tokens as
script and 33,000 as raw project files, generators create whole models in one
line, and queries (`summary`, `find`, `info`, `collisions`) return only what is
asked.

## Exchange with other tools

- **glTF (`.glb`)** export keeps the node tree, shared meshes, PBR materials
  (including glass, IOR, clear coat and glow strength), cameras, lights and
  animations (sampled at 30 fps). Import brings in meshes, materials, cameras
  and lights as an ordinary group.
- **OBJ** carries geometry only.

Textures, skinning and glTF animation import are not supported yet.

## Working together

Several people (and AI agents) can edit one project at the same time.

**In the editor:** open the **Team** tab and press **Share**, then **Copy
invite** and send it to your teammates. They paste it into **Join** (or start
`ultimate-engine-pc-ui "ws://host:7878#key"`). Windows asks once to let the app
accept network connections.

**Without the editor**, on any machine, no GPU needed:

```sh
ult serve game.ult                      # or: cargo install --path collab, then ult-server game.ult
ult user game.ult add anna              # a personal key; --view for read only
ult user game.ult remove anna
ult do ws://host summary --key KEY      # also run, render, sim, export, import, play, ask
ult mcp ws://host --key KEY             # an AI agent joins the team
```

`UE_TEAM_KEY` and `UE_TEAM_NAME` replace `--key` and `--as`.

What happens while you work:

- The server holds the project. Edits show for you at once and reach others live.
- **Selecting an object locks it** (with everything inside it). Teammates see
  your coloured box and name, and cannot change it until you deselect, leave or
  stay idle for 3 minutes.
- An edit based on an outdated value is refused and undone on your screen,
  never silently overwritten. **Undo takes back only your own work.**
- The server saves continuously, keeps backups in `<project>.backups/`, and
  merges changes other tools make to its project file.
- If the network drops, keep working: the editor reconnects and sends your
  changes, refusing only those that clash.

**Security:** signing in never sends the key, but the connection itself is not
encrypted. Use it on a trusted network or a VPN (such as Tailscale), or put a
TLS proxy in front and connect with `wss://`. Keys live in
`<project>.team.json` next to the project; do not share or commit that file.
The owner key grants editing to anyone, so give others personal keys if you may
need to remove them, and change the owner key with `--key` if it leaks.

## Projects

A project is a folder or a single `.ult` file with the same contents:
`project.engine`, `Scenes/`, `Assets/Models/`, `Assets/Materials/`, `Source/`
(Lua and `.ues` code) and anything else you add.

```sh
ult cd game.ult                      # a shell inside the file: ls, cat, cp, mv, rm, edit, ...
ult ls game.ult Scenes
ult unpack game.ult game/            # to a folder, e.g. for git
ult pack game/ game.ult
```

In the `ult` shell a `.scene` file opens like a directory whose entries are the
scene's objects. Changes that would stop the project from loading are refused.

## Workspace

| Crate | Folder | Contents |
| --- | --- | --- |
| `ultimate-engine-core` | `engine-core` | math, geometry, scene graph, commands and undo, project formats, queries |
| `ultimate-engine-render` | `render` | wgpu renderer (PBR, shadows, sky, grid), path tracer, headless capture |
| `ultimate-engine-runtime` | `runtime` | physics (rigid, joints, soft, liquid, particles), behaviors, Lua, playtesting |
| `ultimate-engine-script` | `script` | the scene language and generators |
| `ultimate-engine-collab` | `collab` | team server (`ult-server`), protocol, locks, client sync |
| `ultimate-engine-ai` | `ai-api` | MCP server, assistant, LLM provider, previews (optional layer) |
| `ultimate-engine-player` | `player` | standalone game player |
| `ultimate-engine-cli` | `cli` | the `ult` tool |
| `ultimate-engine-pc-ui` | `pc-ui` | desktop editor |

A `World` is the whole project: shared geometry assets, materials, code and many
scenes. A scene places assets in a node hierarchy; the same asset can be placed
many times. All editing goes through undoable, serialisable commands.

Run the tests with `cargo test --workspace`. The roadmap and design notes are
in [ai/](ai/); the long term vision is in [vision.txt](vision.txt).
