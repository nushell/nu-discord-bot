# nu-discord-bot

A Discord bot that lets people try [Nushell](https://www.nushell.sh) right in a
Discord channel with a `/nu` slash command. Each command's code runs in a fresh
Nushell **0.117** engine inside a WebAssembly sandbox, with a few sample files
to play with. The sandbox has no access to the machine hosting the bot.

```
/nu code: open data/people.csv | where age > 40
```

```
╭───┬───────┬─────┬─────────┬──────────┬────────────╮
│ # │ name  │ age │  city   │ language │   joined   │
├───┼───────┼─────┼─────────┼──────────┼────────────┤
│ 0 │ Chidi │  45 │ Lagos   │ Go       │ 2016-07-01 │
│ 1 │ Dana  │  52 │ Toronto │ C        │ 2014-05-09 │
│ 2 │ Eli   │  41 │ Austin  │ Haskell  │ 2018-01-30 │
│ 3 │ Hana  │  47 │ Osaka   │ Rust     │ 2015-10-05 │
╰───┴───────┴─────┴─────────┴──────────┴────────────╯
```

## Using the bot

- `/nu code: 3 + 4` runs one line of code.
- `/nu` on its own opens a box for several lines:

  ```nu
  def greet [name] { $"hello ($name)" }
  greet world
  ```

`/nu` only works in `#nu-bot` (`NU_BOT_CHANNELS` changes that). Anywhere
else, it answers with a note saying where it works, which only the person who
used it sees.

Pasting a code block (with or without a `nu` tag) works too; the fences are
removed. The reply shows the code that ran, then its output, so everyone in
the channel can follow along. Output too long for one Discord message carries
on in more messages, split between lines so table rows stay whole, up to 5
messages (`NU_BOT_MAX_MESSAGES`); anything past that is cut off.
`/nu code: help commands` lists everything
available, and [docs/examples.md](docs/examples.md) has plenty of things to
show off.

Every command runs in a brand-new engine. Variables, custom commands and saved
files from one command don't exist in the next.

### Files

The sandbox has a small **in-memory** filesystem holding the sample files in
[`sandbox/files/`](sandbox/files):

```
welcome.txt
data/people.csv   data/planets.json   data/config.toml
data/services.yaml   data/inventory.nuon
logs/app.log
```

These commands work on it: `ls`, `open`, `save`, `cd` and `pwd`. `open` parses
files by extension the way Nushell does (with `from csv`, `from json`, ...),
so `open data/people.csv` gives a table. `save` converts tables and records by extension too (text is saved as it is), and
the saved file can be opened again later in the same code:

```nu
[[name score]; [ana 3] [bo 5]] | save scores.json; open scores.json
```

They're the bot's own small versions of these commands (in
`sandbox/src/fs_commands.rs`), not Nushell's. They have the same names and
output columns and the common flags (`ls -a -s -f -D`, globs like `ls **/*.csv`,
`open --raw`, `save -f -a -r`, `cd -`), but not every flag. Nushell's own file
commands need its `os` feature, which doesn't build for WebAssembly.

To change the sample files, edit `sandbox/files/` and rebuild. Keep them
small: they're compiled into the bot and every run gets its own copy.

### `$env`, `$nu` and `version`

Nushell normally fills `$env` and `$nu` from the machine it runs on. In the
sandbox they describe the sandbox instead:

- `$env` holds `PWD` and `HOME` (both `/`, the in-memory filesystem's root),
  `NU_VERSION` and `config`. Changing settings works, for example
  `$env.config.table.mode = "light"`, but colours always stay off.
- `$nu` has `home-dir`, `os-info` (`wasi`, `wasm32`), `startup-time` and
  the `is-interactive`/`is-login`/`history-enabled` flags. There are no config
  file paths, `temp-dir`, `pid` or `current-exe`, since the sandbox has none.
  `$nu` is set when the code starts running, so it can't be used in a `const`
  (`let` works).
- All of Nushell's experimental options are on, as with
  `nu --experimental-options all` (deprecated ones stay off).
  `debug experimental-options` lists them.
- `version` is Nushell's own. Besides the Nushell version, it shows how the
  sandbox was built: the Rust version, the build time (with its UTC offset) and
  the OS it was compiled on, which is usually the machine hosting the bot.

### What's not available

By design: the network, other programs and the terminal (`http`, `^cmd`,
`ps`, `sys`, ...); file commands beyond the five above (`rm`, `mkdir`, `cp`,
`mv`, `glob`, `path exists`, ...) and redirection to files (`o> file`; use
`save`); `use`/`source`/`module`; `print`, `par-each` and background jobs.
`sandbox/src/context.rs` explains each one.

## Running it

You need:

- A Rust toolchain, **1.97.1 or newer** (Nushell 0.117's minimum).
- The WebAssembly target: `rustup target add wasm32-wasip1`
- A Discord application with a bot (below).

### 1. Create the Discord bot

1. Go to the [Discord Developer Portal](https://discord.com/developers/applications)
   and click **New Application**.
2. On the **Bot** page, click **Reset Token** and copy the token. This is your
   `DISCORD_TOKEN`. Treat it like a password.

   The bot doesn't need any of the **Privileged Gateway Intents**. Slash
   commands reach it without them, so leave them all off.
3. Invite the bot to your server by opening this URL, with your application
   ID from the **General Information** page:

   ```
   https://discord.com/oauth2/authorize?client_id=YOUR_APPLICATION_ID&scope=bot+applications.commands&permissions=0
   ```

   `applications.commands` is what lets it add `/nu`. It needs no channel
   permissions, because answers to slash commands don't count as posting
   messages.

The bot registers `/nu` itself each time it starts.

### 2. Configure

Copy `.env.example` to `.env` (it's gitignored) and put your token in it. The
bot reads `.env` from the directory it's **started in**. Real environment
variables work too.

| Variable | Default | Meaning |
| --- | --- | --- |
| `DISCORD_TOKEN` | *(required)* | The bot token. |
| `NU_BOT_TIMEOUT_MS` | `5000` | How long one command's code may run before it's stopped. |
| `NU_BOT_MEMORY_MB` | `256` | Memory cap per evaluation. |
| `NU_BOT_MAX_CONCURRENT` | `4` | How many evaluations run at once; extra commands wait. Worst-case sandbox memory is `NU_BOT_MEMORY_MB × NU_BOT_MAX_CONCURRENT`. |
| `NU_BOT_TABLE_WIDTH` | `80` | Width tables are rendered at. Wider tables wrap badly in Discord, especially on mobile. |
| `NU_BOT_CHANNELS` | `nu-bot` | The channels `/nu` works in, by name or ID, separated by commas (`nu-bot, 123456789012345678`), or `*` for every channel and direct messages. Threads count when their channel is listed by ID. |
| `NU_BOT_MAX_MESSAGES` | `5` | The most Discord messages one reply may take, from 1 to 10. Long output is split between lines; what doesn't fit is cut off. |

`NU_BOT_CHANNELS` is checked by the bot, so `/nu` still shows up in other
channels' command lists. To hide it there too, open **Server Settings →
Integrations →** the bot, and limit the `/nu` command to `#nu-bot`.

The numbers must be whole numbers. The bot refuses to start if one isn't, or if
a quick test run fails with these limits (a memory cap too small for Nushell to
start, for example).

### 3. Build and run

```sh
cargo run --release
```

The first build is slow (about 20 minutes on a laptop). It compiles the bot,
wasmtime, and Nushell a second time for WebAssembly. Later builds only redo what
changed. The result is one self-contained executable with the sandbox and the
sample files embedded in it. On startup it compiles the sandbox, which takes
several seconds (7.5 s on the laptop this was developed on), and then connects:

```
Compiling the nushell sandbox...
Sandbox ready in ...
<bot name> is connected!
Registered the /nu command.
```

Then type `/nu` in a channel on your server. If it doesn't show up yet, reload
Discord (Ctrl+R).

To host it permanently on Windows, see [docs/windows-hosting.md](docs/windows-hosting.md).

### Tests

```sh
cargo test                     # the bot: reply formatting + the real wasm sandbox
cd sandbox && cargo test       # the Nushell side, run natively (fast)
```

The bot's tests run code through the actual WebAssembly sandbox. They check
output, errors and timeouts (including `loop {}`), the memory cap, deep recursion
and nesting, output size, that network and external commands don't exist, that
`open` can't read the host's files and `save` never writes to the host, and that
the host's environment is invisible. They also run every example in
[docs/examples.md](docs/examples.md). To see some sample replies:

```sh
cargo test samples -- --ignored --nocapture
```

The Discord side (registering `/nu`, the code box, sending replies) has no
automated tests; try it on a test server after changing `src/main.rs`.

## How it works

```
Discord ──/nu──▶ src/main.rs (serenity EventHandler::interaction_create)
                   │  not in NU_BOT_CHANNELS? say where /nu works (only to that user)
                   │  no code given? open a multi-line code box (modal) instead
                   │  defer: Discord shows "thinking..." (it wants an answer in 3 s)
                   ▼
                 src/message.rs  extract_code: strip code fences / backticks
                   │
                   ▼  (semaphore: NU_BOT_MAX_CONCURRENT)
                 src/sandbox.rs  Sandbox::run, on its own thread
                   │  new wasmtime Store + instance of the embedded nu-sandbox.wasm
                   │  WASI: stdin = code, stdout = capped in-memory pipe,
                   │        no files, no env, no network
                   │  limits: epoch deadline (time), store limiter (memory),
                   │          max wasm stack (recursion)
                   ▼
      ┌─────────────── WebAssembly sandbox ───────────────┐
      │ sandbox/src/main.rs         read stdin, write result │
      │ sandbox/src/eval.rs         parse → eval → table     │
      │ sandbox/src/context.rs      allowlisted commands     │
      │ sandbox/src/fs_commands.rs  ls/open/save/cd/pwd      │
      │ sandbox/src/vfs.rs          in-memory filesystem,    │
      │                             starts as sandbox/files/ │
      └──────────────────────────────────────────────────────┘
                   │  "ok\n<output>" | "error\n<diagnostic>" | trap
                   ▼
                 src/message.rs  format_reply: code + output in code blocks,
                   │             neutralise backticks, split into messages
                   │             of at most 2000 chars (NU_BOT_MAX_MESSAGES)
                   ▼
Discord ◀──edit the "thinking..." reply, then send the rest as follow-ups
           (mentions disabled on every message)
```

| Path | What it is |
| --- | --- |
| `src/main.rs` | Discord connection, the `/nu` command and code box, configuration, concurrency limit. |
| `src/channels.rs` | Which channels `/nu` works in (`NU_BOT_CHANNELS`). |
| `src/message.rs` | Extracting the code and formatting replies. |
| `src/sandbox.rs` | The wasmtime host: runs the guest with no host access and hard limits. |
| `build.rs` | Builds `sandbox/` for `wasm32-wasip1` and embeds the `.wasm` in the bot. |
| `sandbox/` | The guest: Nushell itself, compiled to WebAssembly. A separate crate and workspace. |
| `sandbox/src/context.rs` | Exactly which Nushell commands exist, and why some don't. |
| `sandbox/src/fs_commands.rs`, `sandbox/src/vfs.rs` | The in-memory filesystem and the commands that use it. |
| `sandbox/files/` | The sample files. `sandbox/build.rs` compiles them into the guest. |
| `docs/examples.md` | Things to try, all run by the tests. |

### Updating to a newer Nushell

1. Bump all the `nu-*` versions in `sandbox/Cargo.toml` together, then run
   `cargo update` in `sandbox/`.
2. Run `cargo test` in `sandbox/` and fix compile errors. The Nushell embedding
   API changes often. The best references are Nushell's own
   `crates/nu-cli/src/eval_cmds.rs` (parse and evaluate), the
   `default_context.rs` files in `nu-command` and `nu-cmd-lang` (the full
   command lists), and `nu-command/src/filesystem/` (what the real `ls`,
   `open` and `save` do, if `fs_commands.rs` should follow a change).
3. Compare those command lists with `sandbox/src/context.rs` and add new
   commands that make sense in a sandbox.
4. Run `cargo test` at the top level. That rebuilds the WebAssembly and tests
   it for real.

## Security

**The security boundary is WebAssembly, enforced by
[wasmtime](https://wasmtime.dev).** Nushell runs as a WebAssembly guest, and the
host (`src/sandbox.rs`) decides exactly what the guest can reach:

- **Files:** nothing on the host. No host directories are mapped into the
  sandbox. From inside it, the host's disk doesn't exist. The files users see
  are part of the guest's own memory: they're compiled into the module, and
  `ls`/`open`/`save` are ordinary code inside the sandbox that works on that
  memory, so they can't reach anything the sandbox can't.
- **Network:** nothing. WASI preview 1 has no way to open connections.
- **Processes:** nothing. WebAssembly can't start programs.
- **Environment:** empty. The bot's environment, including `DISCORD_TOKEN`,
  is invisible. (The token is also removed from the bot's own environment at
  startup.)
- **CPU time:** wasmtime stops the guest when the deadline passes (epoch
  interruption), whatever it's doing. That includes tight loops like `loop {}`.
- **Memory:** each evaluation has a hard cap (`NU_BOT_MEMORY_MB`). Going over
  it stops that evaluation. Saved files count towards it.
- **Stack:** runaway recursion overflows the wasm stack, which stops that
  evaluation cleanly instead of crashing the bot.
- **Isolation between commands:** every command gets a new instance with fresh
  memory. When it ends, everything it did, saved files included, is gone.

There's a second layer inside the guest. Nushell is built without its `os`,
`network` and `sqlite` features, so its file, network and process commands
aren't even compiled in, and only the commands in `sandbox/src/context.rs` are
registered. That file also explains each exclusion. For example, `source`,
`use` and `module` read files while parsing.

Reply formatting is hardened too. Output can't break out of the code block,
can't ping anyone (all mentions are disabled), and takes at most
`NU_BOT_MAX_MESSAGES` messages of Discord's maximum size.

What's left: the bot itself is a normal program that talks to Discord, and the
sandbox is only as strong as wasmtime. Run it under a low-privilege account,
as described in [docs/windows-hosting.md](docs/windows-hosting.md).
