# mcpack

Automation-first Minecraft launcher. Rust workspace (`crates/`), in-game agent (`agent-mod/`, a Java agent, Gradle),
desktop UI (`app/`, Tauri 2 + React; its `src-tauri` is a standalone crate).

- All front ends go through `crates/mcpack-core/src/tools.rs` (`all_definitions()` + `call()`); add new actions there.
  Put each new tool in a `guide::GROUPS` group (a test enforces it). Its description's first sentence is all
  `tools/list` shows agents; the rest is served by `help tool=<name>`.
- Errors: `mcpack_core::Error` with stable `code()`; tool results are JSON.
- `cargo test` (core unit tests), `cargo build`; app: `cd app && pnpm tauri dev`.
- Agent: `cd agent-mod && ./gradlew dist` (Gradle 8.14, JDK 21, emits Java 8 bytecode; `dist/mcpack-agent.jar` is embedded
  by core's build.rs). It is a `-javaagent` driven by reflection with Mojang names; `agent/mappings.rs` writes the
  per-version name mappings. Never touch game classes before `Game.startedUp` (Forge loads them untransformed).
- Mod graph: `core/src/graph/` (`scan` reads jars in parallel, `mod.rs` builds edges, `usage` verdicts, `issues`, `export`).
  Edges point from the user to the used; every edge keeps evidence. Relation ids are listed in `graph::RELATIONS`; the app
  has labels and colours for them in `api/insight.ts` and `graph/colors.ts`.
- Runtime diagnostics: the agent (`Recorder`, `Sampler`, `Memory`) only writes raw stacks and numbers; `core/src/runtime/` does all
  attribution (`blame`), findings and leak comparison, so old recordings profit from fixes.
- History (`core/src/history.rs`, `<pack>/.mcpack/history`): `Launcher::remember_state` before everything that changes a pack; a new
  tool that changes one has to call it. Snapshots are trees of content hashes; `history/diff.rs` reads configs as settings.
- Searches, benchmarks and server tests run in throw-away copies under `<home>/scratch` (`scratch.rs`): never touch the player's
  instance or worlds from there, and keep them out of what the app shows as games (`Launcher::is_scratch`).
- Worlds (`worlds.rs`, `nbt.rs`) are only ever read. What the installed mods add comes from `graph::data`.
- Server: `server/side.rs` decides which mods go along, `server/sync.rs` what moves where; both are pure functions with tests.
- App shell: `app/src-tauri/src/bridge.rs` computes the state of every game from what the core reports; events only trigger it.
- Agent tasks on the client before 1.13 run under the lock of the game's task list: call `Game.letOthersIn` before anything
  that waits for another thread (opening/leaving worlds), or the game deadlocks.
- Content files keep their authors' names (`util::safe_filename`): Forge up to 1.12.2 loads core mods in name order.
- Versions: never edit by hand; `python scripts/version.py bump patch|minor|major|X.Y.Z` updates all
  eight places (both Cargo.toml, package.json, tauri.conf.json, both Cargo.lock). The agent mod is versioned separately.
- CI: `.github/workflows/build.yml` tests on Linux and Windows; a pushed tag `vX.Y.Z` (must equal the version) also builds the
  Windows app, installer and CLI into a draft release, which a person publishes.
- Git hooks (prek, `.pre-commit-config.yaml`; `prek install` once per clone): pre-commit checks version sync,
  API keys, stray archives/binaries, cargo check (workspace + app), app tsc; pre-push also runs `cargo test`.
  Never bypass with `--no-verify`; fix the cause. A CurseForge key never goes in the repo (env `MCPACK_CURSEFORGE_API_KEY`).
- Supported: vanilla, Fabric, Quilt, Forge (1.6+, official installer incl. processors), NeoForge; agent on all loaders
  for MC 1.14.4+ and vanilla/Forge 1.7.10 – 1.12.2. Forge before 1.6 is refused (FML ignores the game dir). New worlds are written by `world.rs` and joined through the agent.
