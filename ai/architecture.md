# Architecture

## Layers

```
engine-core        math, geometry, scenes, commands, storage   (no engine deps)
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

## Security notes

- Project loading validates every resource through the same commands as editing;
  paths are confined to the project.
- MCP `open`/`save` paths must be relative to the server root.
- API keys come from the environment or a password field, are never saved, and
  are not sent over plain http to remote hosts.
- Lua has no io, os, package or load; geometry and script loops are bounded.
