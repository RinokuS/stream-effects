# Stream Effects

**English** · [Русский](README.ru.md)

[![Rust: Linux and Windows](https://github.com/RinokuS/stream-effects/actions/workflows/rust.yml/badge.svg)](https://github.com/RinokuS/stream-effects/actions/workflows/rust.yml)
[![Docker: build and demo](https://github.com/RinokuS/stream-effects/actions/workflows/docker.yml/badge.svg)](https://github.com/RinokuS/stream-effects/actions/workflows/docker.yml)
[![Rust 1.89+](https://img.shields.io/badge/Rust-1.89%2B-b7410e?logo=rust&logoColor=white)](Cargo.toml)
[![Bundled SQLite](https://img.shields.io/badge/SQLite-bundled-075985?logo=sqlite&logoColor=white)](src/schema.sql)
[![MIT license](https://img.shields.io/badge/license-MIT-22863a)](LICENSE)
[![Status: local prototype](https://img.shields.io/badge/status-local%20prototype-6d28d9)](specs/001-stream-effects-v1/spec.md)

**Viewers change the game for 10 seconds. Then the streamer gets their settings back.**

Stream Effects is a local Rust application that turns Channel Points redemptions and
donations into temporary gameplay effects. It decides which effects can run together,
saves the original settings, and verifies that they’ve been restored before marking
a redemption as fulfilled.

> [!NOTE]
> **The demo is a simulator.** It models a redemption and a screen
> blur in memory. It leaves your display, mouse settings, points, and money untouched.
> You can run it without Twitch, Streamer.bot, credentials, or administrator privileges.

[Quick start](#quick-start) · [Docker](#run-with-docker) · [Installation](#installation) · [Build](#build) · [Checks](#checks) · [Troubleshooting](#troubleshooting)

## Quick start

On GitHub, select **Code → Download ZIP** and extract the archive, or clone the repository:

```sh
git clone https://github.com/RinokuS/stream-effects.git
cd stream-effects
```

If the cloned directory has no `Cargo.toml`, run `git switch 001-stream-effects-v1`
to check out the prototype. For a ZIP download, select that branch before downloading.

From the project root, choose one of these commands:

**With [Docker Compose](#run-with-docker)** — no local Rust installation needed:

```sh
docker compose run --build --rm app
```

**With Cargo** — requires [Rust 1.89+ and a C compiler](#installation):

```sh
cargo run --locked -- demo
```

Both commands build the application and run `demo`. The first build needs internet
access to download dependencies. Here’s a sample run with a fictional redemption ID:

```text
0s points:r123-42 blur started
10s points:r123-42 restored
10s points:r123-42 FULFILLED confirmed
Платежи на разбор:
```

The demo uses a **virtual clock**, so you won’t have to wait 10 seconds. The simulator
restores the original setting (`restored`) before the simulated platform confirms
the redemption (`FULFILLED confirmed`). The last line means “Payments to review.”
An empty list means no payments need attention. Each run creates a new redemption ID.

## Local blur on Windows 11 x64

`stream-effects windows blur` requests a real overlay. Use a local desktop
with transparency enabled. From PowerShell, with the game open:

```powershell
cargo run --locked -- windows blur
```

Within **30 seconds**, focus the game and press **F8**. Press **F9** to stop,
even while waiting. Use both keys without modifiers. The overlay follows the
client area for **10 seconds** from technical start. Repeating F8 does not extend it.
Losing focus, minimizing or closing the game also ends it. Run the command
again for a new trial. Linux and Docker cannot display the effect.

Live messages on stderr show elapsed time, how F8/F9 was received, monitor count,
target and overlay bounds, monitor bounds and scale (DPI), filter setup, timer
start and why the trial ended. If F8 times out, no overlay was created.

To check overlay visibility, run `cargo run --locked -- windows blur --debug`
on each monitor in turn. Only `--debug` reports the executable name (no path)
on the first F8, or `имя недоступно` if unavailable. Look for a bright raspberry
square (32×32 physical pixels) at the top left of the same overlay, above the blur.
If only the square appears, check the backdrop and blur filter. If neither appears,
check the selected window, overlay and monitor in the log.

Exit code 0 means the timer elapsed and removal was verified. Check live blur,
focus and controls on the player's monitor. **Exclusive fullscreen (FSE)
is unsupported.** Use windowed or borderless fullscreen mode.
OBS Game Capture does not include the separate Windows overlay. Record
the player's view and OBS results separately in the
[acceptance matrix](specs/003-windows-effects/quickstart.md).
The trial is independent of purchases and Streamer.bot.

### Show the blur in OBS Game Capture

Test off-air on the same Windows 11 PC. The target is **OBS Studio 33.0.3 x64,
Direct3D 11, SDR**. Windows capture and timing still need a hands-on check.
The player sees the game directly. OBS processes its own game texture and
receives only the effect state through local shared memory.

1. In a test scene, set **Game Capture** to the game you will select with F8.
   Keep the camera and chat as separate sources. Check that the game is moving.
2. In **Tools → Scripts → +**, load [stream-effects.lua](integrations/obs/stream-effects.lua).
   Keep [stream-effects.effect](integrations/obs/stream-effects.effect) beside it.
   OBS includes LuaJIT; no separate plugin or WebSocket setup is needed.
3. Open **Filters** on the Game Capture source. Add **Stream Effects** once
   under **Effect Filters**. Keep the source visible and the filter enabled.
4. Run `cargo run --locked -- windows blur --obs --debug`, focus that game
   and press **F8**. Check for moving blur and a raspberry square in the game
   and OBS. Use `cargo run --locked -- windows blur --obs` for blur alone.
   Check **F9** and loss of focus in separate trials.

Unloading the script disables its filter so the game stays visible. After
reloading the script, re-enable the existing filter before the next trial.

The exit code describes the local trial. `OBS: показ не подтверждён` means
viewers may have missed the effect. The player’s trial continues. Check the
selected source, the filter and both files, then start a **new** trial.
Reconnecting cannot replay the previous one. Without `--obs` the application
does not contact OBS.

## Streamer.bot: rehearse offline

```sh
cargo run --locked -- streamerbot test
```

The client and a simulated server exchange WebSocket frames in memory. Each run
uses a disposable database and virtual time. It needs no TCP connection, account,
configuration, password, or input. It exits with an error if the scenario fails or times out.
Two fictional purchases (A, B) and a duplicate A produce these highlights:

```text
TEST 0ms op-2 CANCELED confirmed
TEST 0ms op-1 started
TEST 10000ms op-1 restored 37
TEST 10000ms op-1 FULFILLED confirmed
```

Only a matching update confirms a result. An `ok` reply acknowledges the request.
The [acceptance protocol](specs/002-streamerbot-integration/quickstart.md) distinguishes three levels:

| Level | Evidence |
|---|---|
| Contract tested | Offline tests and two rehearsals. Pause, status, queue and event ordering are simulated facts. |
| Integration tested | Login and both subscriptions on a real bot, including reconnection. No purchase needed. |
| Live verified | End-to-end results, pause, stop and recovery on the qualified test channel and bot version. |

### Observe a Streamer.bot test reward

On the machine running Streamer.bot, copy the [fictional configuration](specs/002-streamerbot-integration/contracts/operator.md)
to `.local/streamerbot/config.json`. Set the channel, reward, group and port for
an isolated test reward. Omit `actions` for observation. Match `auth` to the server:
`required` reads `STREAMERBOT_WS_PASSWORD` from the process environment;
`disabled` requires a server without authentication.

```sh
cargo run --locked -- streamerbot probe
```

The client uses only `ws://127.0.0.1:<port>/`. It reports the version, subscription
gaps and purchase/update pairs by local alias. A synthetic event prints only
`test event ignored`. Type `quit` to exit. Observation
never starts an effect, changes a reward, or opens the processing database.

**NO-GO:** `cargo run --locked -- streamerbot run` checks local recovery and
exits with an error. Its history lives in `.local/streamerbot/`. No real profile
has passed G1–G5. Rehearsal and observation cannot enable processing.

### Manual reconciliation (offline tests only)

If either status lookup (G6) or complete queue listing (G7) is unavailable, the
cycle starts closed, including after a disconnect. The following commands are
tested in the local dispatcher; they are not interactive commands for `test` or `probe`.

1. Under a verified pause, rule out outstanding actions. Use `check` to get the
   current review number, local operation numbers and saved targets.
2. Verify each exact reward/redemption pair and its final outcome in Twitch.
   For example, `resolve 12 7 CANCELED` records a matching outcome for operation
   7 in review 12 as `manual`, never `confirmed`. Use `FULFILLED` only for that target.
3. Check the entire queue, cancel missed pending purchases and verify recovery.
   `checked 12` records completion but keeps admission closed.
4. Release only a pause you are authorized to remove. `resume 12` separately
   requires verified release and a reliable boundary for new purchases. Repeat
   `check` after a stop, queue change or disconnect. Keep admission closed if unsure.

## DonationAlerts via Streamer.bot

**Offline rehearsal** — no accounts, configuration or network:

```sh
cargo run --locked -- donations test
```

The `TEST` report uses fictional rates: 100 RUB for blur and 200 RUB for
sensitivity. Two blurs run in sequence while the mouse effect overlaps both.
The rehearsal checks restoration, duplicates, conflicting details and manual
review after failure or stop. Each run uses fresh temporary state.

**Observe delivery on the host** — enable the password-protected Streamer.bot
WebSocket server on `127.0.0.1`. Put only `{"port":8080}` (adjust the port)
in `.local/donations/config.json` and supply `STREAMERBOT_WS_PASSWORD` through
the process environment. Create a separate action with **Execute C# Code** and
paste [DonationAlertsProbe.cs](integrations/streamerbot/DonationAlertsProbe.cs).
The [local checks (8.1–8.2)](specs/004-donation-integration/quickstart.md)
use synthetic arguments without a subscription or a DonationAlerts account.

```sh
cargo run --locked -- donations probe
```

Wait for `General.Custom`, then trigger the action. It broadcasts only field
availability: `present` or `missing` for `daAmount` and `daCurrency`. Payment
ID and test flag default to `unmapped` because their keys are unconfirmed.
Type `quit` after a report. A disconnect clears the result; EOF fails.
Exit code 0 confirms delivery in this session, even with missing fields.

For an optional provider test, see step 8.3 and the [security review](specs/004-donation-integration/research.md).
The free play-code-live module v1.1.0 persists tokens, logs IDs in debug mode
and can download audio. Use an isolated test profile and test account only.

**NO-GO:** The real route is unverified. A report cannot prove payment identity
or distinguish a test from a real payment. Observation never feeds the rehearsal,
starts effects or issues refunds. There is no `donations run`.

## How effects work

The prototype simulates two effects: screen blur (`blur`) and a change in mouse
sensitivity (`sensitivity`). Each occupies its own resource for 10 seconds.

| Event | What the application does |
|---|---|
| A viewer redeems points while any effect is active | Requests cancellation and a points refund immediately. Redemptions never enter a queue. |
| A donation targets a free resource | Starts the effect immediately with its own timer. |
| A donation targets a busy resource | Queues the effect until the previous one ends and restoration is verified. A new donation doesn’t extend a running effect. |
| The same purchase arrives again | Keeps the original decision and skips the duplicate. |
| Emergency stop | Stops accepting purchases, restores resources, cancels interrupted redemptions, and flags interrupted and queued donations for manual review. |

For example, one viewer redeems points for a screen blur. Three seconds later,
another viewer donates to change the mouse sensitivity:

```text
Time              0s       3s                   10s      13s
Screen            ├──────────── blur ───────────┤
Mouse                      ├──────── sensitivity ────────┤
Channel Points    ├──────── reward group paused ─────────┤
```

At 10 seconds the screen is back to normal, but the mouse effect is still active.
The application would cancel a new points redemption at that moment. At 13 seconds
it lifts its own pause on the reward group. [Read the test](tests/donations.rs)
or run it directly:

```sh
cargo test --locked --test donations independent_deadlines
```

## Run with Docker

Use [Docker Desktop](https://docs.docker.com/desktop/) in Linux container mode or
Docker Engine with the [Compose plugin](https://docs.docker.com/compose/install/linux/).
Run these commands from the directory containing [`compose.yaml`](compose.yaml):

```sh
docker compose version
docker compose build app
docker compose run --rm app
```

The [`Dockerfile`](Dockerfile) builds an optimized binary with Rust 1.89 and the
dependencies pinned in `Cargo.lock`. The final Debian Slim image contains the binary
and its license. The demo runs as a non-root user and exits after printing the list
of payments to review. `--rm` removes the container. To run it again, repeat the last
command. After updating the source, rebuild the image or use the [quick start](#quick-start) command.

**Data.** Compose mounts a named volume called `state` at `/app/.local`. The database
at `demo/state.sqlite3` inside that volume survives container removal and image rebuilds.
Cargo runs keep a separate history in `.local/demo/` on your computer.
`docker compose down` removes the project network and keeps the volume.
Adding `--volumes` deletes the history as well.

**Networking.** Docker runs the offline demo. Run `probe` directly on the host;
container loopback does not reach Streamer.bot on the host.

## Installation

These prerequisites apply only when building without Docker.

| Component | Purpose |
|---|---|
| [Rust and Cargo](https://rustup.rs/) | Rust **1.89.0** or later, edition 2024. |
| C compiler and system linker | `rusqlite` builds SQLite from source. No separate SQLite installation is needed. |
| Git | Clones the repository. You can also download and extract a ZIP archive. |
| `rustfmt` and `clippy` | Check formatting and lint the code during development. |

### Linux

On Debian or Ubuntu, install the build tools:

```sh
sudo apt update
sudo apt install build-essential curl git
```

If you don’t have Rust yet, run the official [rustup](https://rustup.rs/) installer:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Open a new terminal or run `. "$HOME/.cargo/env"` in your current Bash session.

### Windows 10/11 x64

1. Install [Build Tools for Visual Studio](https://visualstudio.microsoft.com/visual-cpp-build-tools/).
   Select **Desktop development with C++**, including MSVC and the Windows SDK.
2. Download and run `rustup-init.exe` from [rustup.rs](https://rustup.rs/).
   For a 64-bit PC, use the `x86_64-pc-windows-msvc` toolchain.
3. Open a new PowerShell window. If you plan to clone the repository,
   install [Git for Windows](https://gitforwindows.org/).

Windows is the target platform. The prototype has been built and tested locally on Linux x86_64.

### Verify the installation

Check that both tools are available:

```sh
rustc --version
cargo --version
```

If you installed Rust through rustup and your version is below 1.89, run
`rustup update stable`. Follow the [quick start](#quick-start) to get the source.

## Build

`--locked` uses the dependency versions in [`Cargo.lock`](Cargo.lock) and stops
the build if Cargo would need to modify the lockfile.

| Task | Command |
|---|---|
| Check the code without producing a binary | `cargo check --locked` |
| Build a debug binary | `cargo build --locked` |
| Build an optimized binary | `cargo build --release --locked` |
| Build and run the optimized demo | `cargo run --release --locked -- demo` |

You can run the binary directly without Cargo. By default, debug builds go to
`target/debug/` and optimized builds go to `target/release/`.

**Linux**

```sh
./target/release/stream-effects demo
```

**Windows · PowerShell**

```powershell
.\target\release\stream-effects.exe demo
```

<details>
<summary><strong>Build offline</strong></summary>

While online, download dependencies into the local Cargo cache:

```sh
cargo fetch --locked
```

You can then build, run, and test offline on the same machine:

```sh
cargo build --release --locked --offline
cargo run --release --locked --offline -- demo
cargo test --locked --offline
```

If `Cargo.lock` changes, you may need to fetch dependencies again.

</details>

## Checks

[GitHub Actions](https://github.com/RinokuS/stream-effects/actions) runs two workflows
on pushes and pull requests. [Rust](.github/workflows/rust.yml) checks the application
on Linux and Windows. [Docker](.github/workflows/docker.yml) builds the image on Linux,
runs the demo, and checks that the database survives container removal.

```mermaid
flowchart LR
    A["Linux and Windows"] --> B["rustfmt and Clippy"] --> C["Tests"] --> D["Release build and demo"]
    E["Docker on Linux"] --> F["Build image"] --> G["Run demo"] --> H["Check SQLite volume"]
```

To run the Rust checks locally, install the tools once with
`rustup component add rustfmt clippy`. Then run:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
cargo run --release --locked -- demo
```

Tests use temporary directories, file-backed SQLite databases, and a virtual clock.
They leave your demo history untouched.

| Scenario | Command |
|---|---|
| Input validation, allowed presets, and database constraints | `cargo test --locked --test input --test store` |
| Competing redemptions, duplicates, and refunds | `cargo test --locked --test rewards` |
| Emergency stop, partial application, and restoration retries | `cargo test --locked --test safety` |
| Concurrent effects and donation queues | `cargo test --locked --test donations` |
| Lost requests or responses and missed redemptions | `cargo test --locked --test reconnect` |
| Restart recovery, single-instance locking, and write failures | `cargo test --locked --test recovery --test storage_faults` |
| CLI arguments, output, and exit codes | `cargo test --locked --test cli` |
| Overlay timing, cleanup and OBS signal | `cargo test --locked --lib overlay` |
| OBS filter with simulated capture and time (standalone LuaJIT) | `luajit tests/obs_filter.lua` |
| Streamer.bot rehearsal and manual reconciliation | `cargo test --locked --test sb_contract --test sb_manual` |

## Storage and recovery

The demo creates `.local/demo/` relative to the **working directory**, not the binary.
Run it from the same directory to keep using the same history.

| File | Contents |
|---|---|
| `state.sqlite3` | Operation history, settings saved before each effect, session state, and reconciliation results. |
| `instance.lock` | Prevents two instances from using the same state. The file remains after a clean exit. |
| `payments.jsonl` | Fallback donation log for SQLite write failures. It may be absent after a normal run. |

The local timer keeps running if the simulated platform disconnects. On reconnection,
the application checks the outcome without replaying the purchase. After an unexpected
shutdown, it checks saved settings and requires operator approval before starting new
effects. The streamer handles any monetary refunds.

> [!IMPORTANT]
> Keep `instance.lock` and the database together. Deleting individual files to clear
> a lock can compromise duplicate detection. Git ignores `.local/`. Keep its contents
> out of public bug reports.

## Troubleshooting

| Symptom | What to do |
|---|---|
| `cargo` or `rustc` not found | Open a new terminal after installing rustup and check the versions again. |
| `linker 'cc' not found` or `link.exe not found` | Check that `build-essential` is installed on Debian or Ubuntu, or that MSVC and the Windows SDK are installed on Windows. |
| `could not find Cargo.toml` | Switch to the project root containing `Cargo.toml` and `Cargo.lock`. |
| The CLI prints `Использование: stream-effects demo` | This is the usage message. Pass `demo` after `--` with Cargo or directly after the binary name. |
| The application can’t acquire the lock | Check for another instance using the same data directory and verify write permissions. |
| The demo reports a stopped session or a required manual check | Preserve the state directory for review. `Resume` and `ManualCheckComplete` are engine events, not CLI commands. For an independent run, open a new empty directory and launch the binary by its absolute path. |

## Architecture and documentation

| Component | Source |
|---|---|
| Event validation and admission rules | [`model.rs`](src/model.rs) · [`engine.rs`](src/engine.rs) |
| Timers, snapshots, and recovery | [`executor.rs`](src/executor.rs) · [`recovery.rs`](src/recovery.rs) |
| Operation state and fallback payment log | [`store.rs`](src/store.rs) · [`schema.sql`](src/schema.sql) · [`journal.rs`](src/journal.rs) |
| Device and platform simulation | [`simulator.rs`](src/simulator.rs) · [`platform.rs`](src/platform.rs) |
| CLI scenario | [`main.rs`](src/main.rs) · [demo contract](specs/001-stream-effects-v1/contracts/simulator.md) |

The project documentation is in Russian: [design decisions](specs/001-stream-effects-v1/research.md),
[requirements](specs/001-stream-effects-v1/spec.md), [data model](specs/001-stream-effects-v1/data-model.md),
and [acceptance scenarios](specs/001-stream-effects-v1/quickstart.md).

### Roadmap

1. Verify group pauses, cancellations, and fulfillment with a test Twitch reward through Streamer.bot.
2. Verify the four windowed modes and [test OBS Game Capture off-air](specs/003-windows-effects/quickstart.md).
   Compare both outputs, check timing and verify recovery after disconnects.
3. [Test DonationAlerts delivery without a paid bridge](specs/004-donation-integration/quickstart.md).
   Plan a [direct client](specs/004-donation-integration/plan.md) to verify payment
   identity, test events and missed notifications.
4. Test independent emergency recovery before enabling effects that persistently change system settings.
5. **Final milestone: a desktop interface for setup and daily use.** A streamer should be able
   to start on a clean Windows 11 PC without running terminal commands. The setup wizard will:
   - Detect installed packages and automatically install all missing prerequisites.
   - Walk through configuration and account connections one step at a time.
   - Check each step when the user clicks **Next**, wherever possible. For example, connect to
     the local Streamer.bot WebSocket server and verify its `Hello` response. An open port alone
     is not enough.
   - If a check fails, stay on the step, explain how to fix it, and offer a retry. Ask for
     manual confirmation when only the user can verify the result, such as visible game blur.

### Contributing

Before changing behavior, review the [plan](specs/001-stream-effects-v1/plan.md)
and [tasks](specs/001-stream-effects-v1/tasks.md). Include a regression test with
bug fixes and run the [checks](#checks) before submitting changes.

When reporting a bug, include your OS, `rustc` version, the command you ran, and
the expected and actual results. Use fictional IDs and remove personal data from logs.

### License

Stream Effects is available under the [MIT License](LICENSE). You can use, modify,
and distribute the code, including commercially. Keep the copyright and permission
notices in all copies or substantial portions of the software.
