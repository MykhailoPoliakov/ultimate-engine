# Architecture

## Layers

```
engine-core        math, geometry, scenes, commands, storage   (no engine deps)
  collab           team server, protocol, client sync          (no GPU)
  render           wgpu drawing and headless capture
  runtime          physics, behaviors, Lua
    script         scene language: the shared front door
      ai-api       MCP, assistant, providers, previews   (optional)
      cli          the `ult` tool
      pc-ui        editor
  player           standalone game window (also used by the editor)
```

## Decisions and their trade-offs

**Everything is a Command.** Authoring changes are small serialisable values
that are validated and return their inverse. One path gives undo, atomic
scripts, safe AI edits and, later, collaboration. The cost is that UI code
clones a node to change it, which is cheap at editor scale.

**World = assets + materials + scenes + code.** A scene places shared assets in
a node tree. Editing the shape of one instance copies the asset (copy on write),
so "shared" never surprises.

**Geometry keeps parameters.** Meshes are derived on demand per level of detail
and cached by asset revision. Editing and AI change numbers, not vertices.
Raw polygon meshes are one more geometry kind.

**Plain node fields instead of an ECS.** Transform, mesh, material, body and
behaviors are fields. Simple to serialise and inspect; revisit if the runtime
needs thousands of dynamic entities.

**One JSON schema, two containers.** `storage` reads a folder or a `.ult` file
into the same path-to-bytes map, so every feature works on both. `.ult` is
rewritten atomically as a whole, which is fine up to hundreds of megabytes;
a chunked, append friendly container would be the next version.

**A line based language instead of JSON tool calls.** It costs about 7x fewer
tokens than the project files, loops and generators multiply output per token,
and errors name the line and suggest the fix. Four MCP tools keep the standing
schema cost low; `help` loads the reference only when needed.

**Declarative behaviors first, Lua second.** Common game rules need no code and
are editable in the inspector. Lua (sandboxed, with time and memory limits)
covers the rest. Visual scripting can generate the same data later.

**Animation is a behavior.** Keys live on the node with per-channel values;
core samples them, so the runtime, editor scrubbing, previews and glTF export
agree. The editor shows a posed copy of the scene and never writes it back.

**Runtime works on a copy.** Play mode and `sim` clone the world, so playing
never changes the project.

**Simulated shapes are ordinary meshes.** Soft bodies and liquids get a private
asset in the game's copy and rewrite its geometry once per displayed frame, so
renderers, picking and export need no special cases. Rigid and soft bodies are
Rapier; the fluid solver works on a snapshot of the colliders, so it runs in
parallel with Rapier's step and pushes back afterwards. `settle` is the only
way results reach the project, as ordinary undoable commands.

**Two renderers, one scene.** The rasterizer draws the interactive view; the
path tracer (`render::trace`) makes photorealistic pictures from the same
`World`. The path tracer is plain compute shaders, so it needs no ray tracing
hardware. Meshes get a BVH each, cached by asset revision, and a top level tree
places instances, so editing a transform rebuilds only the top. It keeps one
call site for light sampling and traversal, because DirectX's FXC compiler
inlines every call and takes minutes otherwise. Physics tests (furnace,
analytic light, brute force comparison) guard the shader.

**Team sync sends per-entity changes, not operations.** A change records the
value it started from (`collab::change`). The server applies it only if that
value is still current, so nobody's work is overwritten, and clients converge
because the server's order wins. Changes are found by diffing the local world
against the last known one, so every editing path (gizmos, scripts, undo, AI)
syncs without special code. The cost is a diff per edit, linear in scene size.

**Optimistic local copy.** A member's edits show immediately; a refusal undoes
them. Locks on selected objects make refusals rare. Node ids come from a block
per member, so concurrent creation never collides.

## Security notes

- Project loading validates every resource through the same commands as editing;
  paths are confined to the project.
- MCP `open`/`save` paths must be relative to the server root.
- API keys come from the environment or a password field, are never saved, and
  are not sent over plain http to remote hosts.
- Lua has no io, os, package or load; geometry and script loops are bounded.
- The team server signs members in with a nonce and HMAC-SHA256, so keys are
  not sent; it validates every edit like a local one, checks roles and locks,
  and limits connections and message size. Traffic is not encrypted without a
  TLS proxy.
