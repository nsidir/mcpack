# mcpack

A minimal, automation-first Minecraft launcher. Every action — creating packs and profiles,
adding mods, tweaking settings, launching, testing, hot reloading — is a plain call, so the
same operations work from the **desktop app**, the **`mcpack` CLI**, scripts, or (optionally)
**AI agents over MCP**. Nothing requires AI.

- **Declarative packs**: `pack.toml` is the source of truth, `pack.lock` pins exact files.
- **Automatic dependencies**: adding a mod pulls in its required dependencies (transitively),
  plus dependencies that jars declare but Modrinth/CurseForge metadata misses.
- **Error catching**: `check` validates every jar (missing deps, wrong Minecraft/Java version,
  incompatibilities, duplicates); `diagnose` turns crashes into structured problems;
  `doctor` fixes what it can automatically and repeats until clean, also after a crash; `repair`
  replaces damaged files of the game, its loader, Java and the mods.
- **Testing**: `smoke_test` launches the game, waits for the title screen, can create a world,
  run commands and take a screenshot, and returns pass/fail with a diagnosis.
- **Hot reload**: edit the pack while the game runs — resource packs/datapacks reload live,
  rebuilt mods can have their code hot-swapped into the running game (`dev.hotswap`), and
  changes that need a restart are reported with the reason (or restart the game and rejoin
  your world automatically with `dev.restart = "auto"`).
- **Mod graph**: who needs, uses, supports or breaks whom — from dependencies, recipes, tags,
  configs, scripts and the code itself — and for every mod whether anything in the pack uses it.
  Works on packs, on instance folders of other launchers and on modpack zips.
- **Runtime diagnostics**: every game leaves a recording of CPU time per thread and mod, garbage
  collection and memory growth; a running game can be sampled and checked for leaks.
- **History**: every launch and every change leaves a snapshot of the pack. Compare any two down to the
  single setting in a config file, and go back with one click, worlds included if you like.
- **Find what broke it**: when the game worked before and does not now, mcpack starts throw-away copies of the
  pack with halves of what has changed since, until it knows which mod or setting it is.
- **Worlds are safe**: before a mod goes or the version changes, mcpack reads your worlds block by block and lists
  exactly what would vanish. It asks before it starts a game that would change a world for good.
- **Benchmark**: average FPS, 1 % lows and graphics memory of every shader and resource pack, measured in the
  same view of the same world.
- **Dedicated server**: a server folder from the pack (without the mods only players need, with a fitting
  `docker-compose.yml`), a test whether it starts, and configs kept the same on both sides over SSH.
- **The same settings everywhere**: keys, sound and language changed in one pack are changed in all (if you want).
- **Every loader, every version**: vanilla, Fabric, Quilt, Forge and NeoForge on any Minecraft
  version they exist for (Forge from 1.6 on, installed from its official installer). The
  in-game agent (status, commands, worlds, screenshots, live reload) works on all of them from
  Minecraft 1.14.4 on, and on vanilla and Forge 1.7.10 – 1.12.2 (not 1.13 – 1.14.3). Modrinth and CurseForge, `.mrpack` and
  CurseForge `.zip` import/export for all loaders. Offline accounts.

## Layout

| Path | What |
| --- | --- |
| `crates/mcpack-core` | The launcher library. `tools.rs` is the single tool surface for all front ends |
| `crates/mcpack-mcp` | The `mcpack` binary: CLI (`call`, `dev`, `tools`) and MCP server (`serve`) |
| `agent-mod/` | Tiny Java agent (`-javaagent`, not a mod) injected into launches: status, commands, screenshots, worlds, live reload — one jar for every loader and version |
| `app/` | Desktop UI (Tauri 2 + React) linking mcpack-core in-process |
| `examples/` | Example `pack.toml` |

## Run it

Ready-made Windows builds are under [Releases](https://github.com/nsidir/mcpack/releases). From source:

Prerequisites: Rust (stable), Node.js + pnpm (for the app). Java is downloaded automatically.

```sh
# Desktop app
cd app
pnpm install
pnpm tauri dev

# CLI
cargo build --release            # -> target/release/mcpack(.exe)
mcpack call pack_init dir=./mypack minecraft=1.21.1 loader=fabric
mcpack call pack_add pack=./mypack id=sodium
mcpack call smoke_test pack=./mypack profile=test
mcpack dev ./mypack              # launch + hot reload + live logs
mcpack tools                     # list every tool
```

### Optional: AI agents (MCP)

`mcpack serve` is an MCP server over stdio exposing every tool. For Claude Code, this repo's
`.mcp.json` registers it (run `cargo build --release` first). Anything an agent does shows up
live in the app's Activity view, and games it launches appear in the app too.

## pack.toml

```toml
[pack]
name = "my-pack"
minecraft = "1.21.1"
loader = { kind = "fabric", version = "latest" }

[jvm]
memory = "4G"

[options]                       # options.txt
renderDistance = 12

[config."config/sodium-options.json"]   # patch mod configs (json/toml/properties/txt)
"quality.weather_quality" = "FAST"

[[mods]]
id = "sodium"                   # Modrinth slug (default source)

[[mods]]
source = "curseforge"
id = "jei"

[[mods]]
source = "file"                 # a mod you're developing: hot-reloads when rebuilt
path = "../mymod/build/libs/mymod.jar"

[profiles.test]                 # profiles overlay the base pack
agent = true
options = { renderDistance = 4 }
disable = ["iris"]

[server]                        # server_export / server_sync
memory = "6G"
exclude = ["controlling"]       # ids of mods that stay off the server; `include` takes one along

[dev]                           # hot reload (watch_start / mcpack dev / the app's Hot reload switch)
restart = "ask"                 # "ask" (report restart_needed) or "auto" (restart + rejoin the world)
config_reload = "restart"       # or "resources" for mods that reload configs with F3+T, or "none"
hotswap = true                  # launch with a local JVM debug port; rebuilt mods' changed method
                                # bodies are swapped in without restarting
```

### Hot reload: what applies how

| Change | Running game |
| --- | --- |
| Resource packs, data packs (`overrides/`, content) | Reloaded live (`F3+T` / `/reload` via the agent) |
| Configs | Restart, or a resource reload with `config_reload = "resources"` |
| Rebuilt mod, code inside existing methods | Hot-swapped with `hotswap = true` (JDWP class redefinition) |
| Rebuilt mod adding methods/fields/classes, mixins, mod metadata (`fabric.mod.json`, `mods.toml`…), access wideners/transformers | Restart (the JetBrains Runtime as `jvm.java` allows more to be hot-swapped) |
| Mods added or removed, JVM/loader/Minecraft settings, `options.txt` | Restart: mod loaders load mods and apply mixins only at startup |

Hot-swapped mod jars are written to the instance at the next launch (a running game keeps
its mod jars open). Classes the game has not loaded yet and assets inside a swapped jar keep
their old version until then.

Files in `overrides/` (and `profiles/<name>/overrides/`) are copied into the instance.
Instances live in `<pack>/run/<profile>`.

## Importing modpacks

`import_pack` reads `.mrpack` files and CurseForge zips, and says in `ready` and `todo` what is missing before the
pack can be launched:

- **CurseForge packs need an API key** (free: <https://console.curseforge.com>), unless the build has one built in.
  Enter it in the app's settings, or with `mcpack call config_set key=curseforge_api_key value=…`.
- **Files to download by hand**: some authors only allow downloads from their project page. Save those files in your
  Downloads folder or in `<pack>/manual`; mcpack recognizes them by their hash. `launch allow_missing=true` starts without.

Content keeps the file names its authors gave it, because Forge up to 1.12.2 loads core mods in that order.
A `filename` in an entry of `pack.toml` changes the name.

Without `jvm.memory`, mcpack chooses by the number of mods and the computer's memory.

## Closing games

`stop` asks the game to save and close, and waits for that as long as it works (up to five minutes). Before the
game itself has started, `stop` cancels the launch.

## History

Before each launch, and before every change made with mcpack, the state of the pack is kept: `pack.toml`, `pack.lock`,
mods, configs, options. Files are stored once under `<pack>/.mcpack/history`, and mods that the shared store has anyway
take no space at all. The last 40 automatic snapshots are kept (`history_limit`), those you name yourself always.

- `history_list`, `history_diff` (app: *History*): mods with their versions, and for configs each setting
  (`performance.chunk_builder_threads: 0 → 4`) and the lines. JSON, TOML, properties, Forge `.cfg` and `options.txt` are
  read as settings, so a file that was only written in another order does not count as changed.
- `history_restore`: everything, single files (`only`), or with the worlds in it (`worlds=true`). The state before is
  kept first, so this can be undone as well.
- `history_save worlds=["*"]` keeps worlds, too. Only region files that have changed are stored again.

### Finding what broke the game

`bisect_start` (app: *Diagnostics*) compares the pack with the last snapshot that reached its menu and tries halves of the
changes in a copy of the instance until one is left: a mod, a config file, or several that only fail together. Mods that
need each other are tried together, and a try that fails in another way than the first does not count. With `world=` the
copy also enters a copy of that world; with `manual=true` you look at each game and say whether the problem is there. `good=none`
searches among all mods when there is no snapshot that worked.

## Worlds

`world_check` (app: *Worlds*) reads `level.dat`, every chunk, chest and inventory of a world, and compares the blocks,
items, entities and dimensions in it with what the installed mods add. `without=["create"]` answers what would vanish if that mod
were taken out; the app shows it when you remove a mod. Nothing is ever written. Names that mods only make up while the
game runs cannot be seen in their files; those are listed as doubtful instead of lost.

When a launch would change a world for good (its mods are gone, or the version is another one), the app asks first. Worlds up to
2 GB are put into the history before that game starts.

## Dedicated server

`server_export` (app: *Server*) writes `<pack>/server`: `docker-compose.yml`, `start.sh`, `start.bat` and `data/`. Which mods
are for players only comes from their own metadata, from Modrinth, and from what other mods need; the result says why for
each one. `server_test` starts that server once in a throw-away folder; with `fix=true` it leaves out mods that turn out to
be for players only, until it starts.

`server_sync target=user@host:/srv/mc` brings mods to the server and configs both ways, by what has changed on each
side since the last time. What changed on both is left alone until you say which one is right (`prefer`). Worlds, players
and logs are never touched. It uses your `ssh`, without asking for passwords. See it first with `dry_run=true`.

## Benchmark

`benchmark_start` (app: *Diagnostics*) opens the game once in a throw-away copy with your settings, stands still in the same
place, and switches from one shader or resource pack to the next. At the end it measures the plain game again: the difference
is the noise, and a pack that costs less than that costs nothing. Graphics memory comes from the driver: NVIDIA tells what is used,
AMD how much less is free, others nothing. Shaders need Iris or OptiFine in the pack.

## Mod graph

`mod_graph` (app: *Mod graph*, or *Inspect a modpack* for packs of other launchers) opens every jar
and relates the mods. An edge points from the mod that uses to the one it uses:

| Relation | Read from |
| --- | --- |
| requires, optional, incompatible, bundles | mod metadata of every loader, including `@Mod` annotations and `mcmod.info` |
| materials, makes, machines | recipes, loot and world generation data |
| tags, loads_with, overrides | tag files, load conditions, files shipped for another mod's namespace |
| code | class references, item ids and mod ids in the bytecode |
| config, script | config files, KubeJS and CraftTweaker scripts, data packs |

Every edge has a weight and its evidence. `mod_usage` answers "is this mod used?" with *required*,
*used*, *optional* or *unused*, what would stop loading without it, and which libraries only it
needs. *Insights* lists libraries that nothing uses any more, ores and materials that several mods add, and mods that do the same
job; with `find=` it looks up an item, recipe, tag or config. `out=` exports JSON, GraphML, DOT, CSV
or a Chrome trace of the scan. References that only exist at runtime (names built from pieces, reflection) are not seen.

## Runtime diagnostics

The agent samples all threads ten times a second and charges the CPU time each thread really used to
the mod on its stack; mixins count for the mod that added them. The recording is in
`<instance>/.mcpack/runtime` (last five games), is saved every 20 s and so survives a crash.

- `runtime_report` (app: *Diagnostics*): threads and mods by CPU time for starting, menus and playing,
  hottest methods, what threads wait for, garbage collection, memory trend, and findings in words.
- `runtime_sample`: the same for the next seconds of a running game, in finer steps.
- `memory_check`: counts live objects per mod and compares with the previous count. What a mod keeps in
  plain Java lists and maps appears as Java objects; agent method `heap_dump` writes a full dump for that.

Recording costs about 2 % of one core. Garbage collection, the compiler and graphics driver threads are
not Java threads and are only reported as a sum. It needs a game launched by mcpack with the agent on.

## Data

`MCPACK_HOME` (default `%APPDATA%\mcpack` / `~/.local/share/mcpack`): shared caches,
`config.toml`, `sessions/` (running games, visible across processes), `activity.jsonl`
(journal of every tool call), `packs.json` (known packs), `shared-settings.json` (settings that all packs share),
`scratch/` (throw-away copies of searches, benchmarks and server tests; deleted when they end).

## Loaders

| Loader | Install | Mods read by `check` |
| --- | --- | --- |
| Fabric / Quilt | launcher profiles from meta.fabricmc.net / meta.quiltmc.org | `fabric.mod.json`, `quilt.mod.json` |
| Forge | official installer: legacy profiles (1.6 – 1.12.2) or installer processors (1.13+) | `META-INF/mods.toml`, `mcmod.info` |
| NeoForge | official installer (1.20.1 builds come from `net.neoforged:forge`) | `META-INF/neoforge.mods.toml`, `META-INF/mods.toml` |

`pack.loader.version = "latest"` picks the recommended Forge build (newest when none is
recommended), the newest stable Fabric/Quilt/NeoForge build.

## The in-game agent

The agent is a plain Java agent (`agent-mod/`, Java 8 bytecode, no dependencies) added with
`-javaagent`, so it is the same jar on every loader. It reaches the game through reflection
using Mojang's names, translated to what the game runs with by a mappings file the launcher
writes per version: Mojang's mappings (obfuscated vanilla), plus Fabric intermediary (Fabric,
Quilt) or the SRG mappings from the Forge/NeoForge installer; none for unobfuscated versions
(26.1+) and for Forge 1.20.6+ / NeoForge 1.20.5+. On 1.7.10 – 1.12.2 (vanilla and Forge) it uses
MCP names (MCP's `joined.srg` and stable CSVs). Minecraft 1.13 – 1.14.3 has neither, so no agent there. It stays passive until the game has finished starting.

New worlds are written by the launcher (a 1.12.2-format `level.dat` that every newer version
upgrades) and then joined through the agent, so world creation works the same on all versions.

```sh
cd agent-mod && ./gradlew dist    # writes dist/mcpack-agent.jar, embedded at cargo build
```
