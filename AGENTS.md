# Handy Desk development guide

## Git workflow

* Commit and push changes directly to `main` by default.
* Do not create or push task branches unless the maintainer explicitly requests one.

## Project Layout

### Directory Structure
* `src/` Rust app
* `src/server/` audio / clipboard / input / video / network
* `src/platform/` platform-specific code
* `apps/desktop/` GPUI desktop controller and host application
* `apps/mobile/` GPUI Android and iOS client
* `server/` account server, shared device protocol and React/Vite management UI
* `flutter/` archived frontend source and fixtures; outside product builds
* `libs/hbb_common/` shared with the server: rendezvous proto, sockets, `Config` core
* `libs/base/` (crate `base`) application-shared: option keys, message proto, platform code
* `libs/scrap/` screen capture
* `libs/enigo/` input control
* `libs/clipboard/` clipboard
* `libs/base/src/config/keys.rs` the single import path for all options

### Key Components
- **Remote Desktop Protocol**: Direct encrypted transport in `libs/base/src/direct_transport/`, with the host listener in `src/direct_server.rs`
- **Screen Capture**: Platform-specific screen capture in `libs/scrap/`
- **Input Handling**: Cross-platform input simulation in `libs/enigo/`
- **Audio/Video Services**: Real-time audio/video streaming in `src/server/`

`hbb_common` is maintained inside this repository; its source revision is recorded
in its upstream provenance file. Keep transport/configuration primitives there and
application protocol definitions in `libs/base`. `base::config::keys` is the
single import path for application options. Neither shared crate may depend on
host or client application code.

### UI Architecture
- **UI**: GPUI native applications.
  - Desktop: `apps/desktop/`; default features include the controller and host roles in the same executable.
  - Mobile client: `apps/mobile/` with `mobile-session`.
  - Framework source: `vendor/gpui/`; shared application presentation and interaction live in `crates/native-ui/`; frame ownership contracts live in `crates/session-model/`.
  - The root `rustdesk` crate supplies core/media APIs; its old binary is not a GUI entry point.

## Rust Rules

* Parse external inputs at their trust boundary and retain the validated type
  inside the process. Network, persisted files, configuration, FFI and public
  library APIs are boundaries. Internal calls should use those type guarantees.
* Authorization expiry, revocation and connection state can change after parsing;
  check the current observation when granting or continuing a session.
* External failures use `Result` + `?` or explicit handling. Preserve their cause;
  do not hide errors with defaults or classify every failure as missing data.
* Avoid `unwrap()` in production. Prefer types and control flow that express an
  invariant; a proven internal invariant may use `expect("invariant: ...")`.
  Tests and poisoned-lock acquisition retain their existing conventions.
* Borrow shared state and clone only the returned data. A single-peer lookup or
  session check must not copy the entire access policy or unrelated session keys.
* Keep locks short and release guards before `.await` or blocking I/O.
* Do not add dependencies unless needed.
* Keep code simple and idiomatic.

See [the project-specific simplification rules](docs/development/defensive-programming.md)
for trust boundaries, review questions and validation commands.

### Logging

* `debug` and above are written to the log file. A log call that can fire
  repeatedly (per packet, frame, input event, or loop iteration, or at a rate a
  peer controls) must not use `debug` or higher unthrottled.
* For such a site, pick one:

  * `log::trace!` when the event is expected and the line only helps while
    actively debugging;
  * `hbb_common::throttled_log!(interval, level, ...)` when it signals a fault
    that should still show up in a user's log. It keeps one line per interval
    with a count of the rest. Use `hbb_common::log_throttle::LogThrottle`
    directly only when the decision drives more than one log call.

## Tokio Rules

* Assume a Tokio runtime already exists.
* Never create nested runtimes.
* Never call `Runtime::block_on()` inside Tokio / async code.
* Do not hide runtime creation inside helpers or libraries.
* Do not hold locks across `.await`.
* Prefer `.await`, `tokio::spawn`, channels.
* Use `spawn_blocking` or dedicated threads for blocking work.
* Do not use `std::thread::sleep()` in async code.

## Native application boundary

`one-kvm/` is the separately built, bare-metal Web KVM host requested by the
maintainer. Its Rust/WASM browser frontend is governed by `one-kvm/AGENTS.md`;
the GPUI-only UI rules below apply to the existing desktop/mobile applications.

* GPUI is the native application frontend. The account server serves `server/web`, which uses React and Vite. Product builds and CI must not require Flutter, Dart, or Flutter Rust Bridge code generation.
* The root crate defaults to native GPUI core features on desktop and mobile. Do not add an implicit Flutter fallback for a target platform.
* Retained Flutter source, bridge inputs and old packagers are historical compatibility material. Do not use them as application entry points or add new product UI there.
* Do not run `flutter_rust_bridge_codegen` locally or restore a product codegen workflow.
* Keep retained native keyboard fixtures available to Rust tests.
* The management UI uses the HTTP API under `server/`. Keep the native GPUI media and input paths independent of the browser.

## Supported Platforms

* Deploy applications natively on physical devices. Do not add container deployment targets. CI/build containers are allowed for compiling and packaging native applications.

* Windows 11 x86_64; Linux x86_64 with Wayland.
* macOS 26 on Apple Silicon; iOS 26 and iPadOS 26.
* Android ARM64, minimum Android 15 / API 35. Android, iOS and iPadOS are client-only; host support is desktop-only.
* The desktop executable supports controller and host roles. Shared protocol code must not depend on either application implementation.
* Hardware decisions use actual capture, codec, and rendering capabilities, not manufacture dates or model-name lists.

## Editing Hygiene

* Change only what is required.
* Prefer the smallest valid diff.
* Do not refactor unrelated code.
* Do not make formatting-only changes.
* Keep naming/style consistent with nearby code.

### Imports

* One `use` per crate. Everything a file takes from the same crate goes in a
  single braced block, not one statement per item:

  ```rust
  // no
  use base::fs;
  use base::message_proto::*;

  // yes
  use base::{fs, message_proto::*};
  ```

* The only reason to split is a `#[cfg(...)]` that does not apply to the whole
  block -- an attribute binds to one item, so a differently-gated import has to
  stand on its own. A `pub use` re-export likewise cannot join a plain `use`.

  ```rust
  #[cfg(not(feature = "flutter"))]
  use base::fs;
  use base::message_proto::*;
  ```

* When splitting an existing `use` because some of its items moved to another
  crate, fold each side into that crate's existing block rather than leaving a
  second statement behind.

### Comments

* Avoid comments unless they explain a non-obvious reason, constraint, or workaround.
* Never restate what the code does; prefer clearer code instead.
* If the code is self-explanatory, add no comment.

### Be minimally invasive

* For an explicitly requested simplification, remove the redundant check, copy
  or branch directly. Keep the change local and preserve protocol/storage
  formats; do not retain a parallel implementation solely to make it additive.
* Prefer purely additive changes: layer new (`#[cfg]`-gated) blocks or new functions around existing code instead of restructuring it. The ideal diff for a fix adds lines and modifies/deletes none.
* Do not extract or reshape existing code just to enable your new code; look for a mechanism that leaves existing lines untouched (e.g. hide/show an existing object instead of refactoring its construction into a helper for rebuilding).
* Accept a little duplication over a restructure. A new function that repeats a few lines of an existing one is a better diff than reshaping the original so both can share it.
* Put new logic in self-contained functions in the module it belongs to (platform-specific logic in `src/platform/`, with `use` inside the function body to avoid churning shared import blocks). Call sites in shared files (`src/tray.rs`, `src/core_main.rs`, `src/server/connection.rs`, …) should be thin one-line hooks.

### Scope check before touching shared code

* Before changing a shared trait, a shared struct, or the signature of a widely used function, check whether the bug or feature is specific to one path. If it is, keep the change inside that path unless that is impossible, and say in the PR why it was.
* If an unrelated caller needs `Default::default()`, `None`, or another placeholder solely to satisfy a signature you changed, the diff is too broad: stop and redesign.
* The expected shape of a fix is a new function in the feature's own module, plus at most a new field or a thin hook in the shared code it needs. Feature-specific state belongs beside the feature's existing state, not in a new abstraction every caller has to learn.

### Mandatory regression-surface check

Before considering any implementation complete, perform a minimization pass over the final diff.

* Inspect every modified existing file and every modified existing code path. Each must be strictly necessary for the requested change. Revert changes that are merely cleanup, refactoring, consistency improvements, or fixes for pre-existing issues.
* For new features, preserve the existing implementation path when the feature is disabled or unsupported whenever practical. `feature off` should run the old code, not a rewritten equivalent.
* Do not route existing behavior through a new abstraction merely to share code with the new feature. Prefer a parallel new function or a small amount of duplication over changing a proven existing path.
* Keep new implementation logic in new or feature-specific modules. Changes to shared/core files should normally be thin hooks, capability checks, or protocol plumbing.
* Do not fix unrelated pre-existing bugs in the same PR. Put them in a separate change unless they directly block correctness or security of the requested work.
* For submodule bumps, inspect the exact commit range and ensure unrelated changes are not being pulled into the parent PR.
* Before finalizing, explicitly report the regression surface: list the existing files and existing runtime paths whose behavior changed, and explain why each change is unavoidable.
* During review, treat an unnecessarily modified legacy path as a review finding even if tests pass and the rewritten behavior appears equivalent.

### Corner cases raised in review

A refactor added to cover a corner case rarely converges. Each new counter, timestamp, cache or eviction/expiry rule interacts with state that existing code relies on, and the next review round finds the problems it introduced.

* A corner case is still worth fixing when the fix is easy and low-risk: a local change of a few lines that adds no state and changes no existing lookup, such as moving a check or refusing bad input earlier.
* When the only fix needs new state, a new lifecycle rule or a restructure, and the code already fails cleanly there or behaves as master does, document it as a known limit in the PR instead. Anything beyond the easy fix needs the maintainer's explicit go-ahead first.
* Before adding state that reorders, expires or reuses existing data, list every lookup that reads that data and check each one still holds.
* Prefer a clean failure, where the operation reports an error, over machinery that tries to make a rare case succeed.
* A severity label from any reviewer (P1, Critical, Major) is not a triage result. Apply the next rule by consequence, not by label.
* A corner case whose fix needs new state is fixed only when it crashes, loses data, weakens security, or a user has reported it. A rare cosmetic or layout glitch (e.g. rotation during an active drag, a feature that is off by default) is a known limit: reply once, list it under "Known limits" in the PR body, and leave the code alone.
* When a finding is about behavior an earlier commit of this same PR introduced, fix it by removing or simplifying that commit, not by adding a layer on top.
* Judge growth across all rounds, not per round. If review follow-ups have grown the non-test diff by more than half of the first fix, or added a new kind of state (handles into another component, cross-component references, deferred / post-frame callbacks, timers, caches, flags), stop and ask the maintainer before pushing.
* When keeping the user's preferred state is hard in a rare case, fall back to a deterministic default computed from the current inputs. Do not coordinate mutable state across components or frames to preserve the preference.

## Tests

* A fix gets regression tests for the reported behavior only: they fail on master and pass with the fix. One to three tests is normal.
* Assert what the user sees or what the API returns. Do not test private state, the order an algorithm runs its steps in, or each corner case raised in review.
* Do not add test infrastructure (browser runners, golden/screenshot harnesses, new mock layers, test-only hooks in production code) for a bug fix unless the maintainer asks.
* If the test diff is more than twice the fix, cut it back to the tests that pin the reported behavior. A state that needs long setup to reach is usually too rare to fix.
* When the number of tests needed to describe the behavior keeps growing, the implementation is too complex: simplify it instead of adding tests.
* New product UI tests belong to the GPUI application or framework being changed. Retained Dart tests are historical source and are not part of product CI.
* Rust unit tests go in a `#[cfg(test)]` module beside the code. Windows and Unix GPUI workflows exercise the same native features as the packages; the native management matrix covers its libraries on desktop and mobile targets. Gate tests on a feature or target only when the code under test is gated. Pure helpers should remain testable without a physical display or GPU.
* Add new platform or optional-feature regression commands to the relevant `gpui-*` workflow or its validation script. Filters must match tests, so an empty test selection cannot pass silently. Do not add a Flutter build to obtain native core coverage.

## Reviewing a PR

* Review only what the diff introduces. Verify ownership with `gh pr diff` before reporting a finding — if the offending lines are untouched context, it is a pre-existing problem, not this PR's.
* List pre-existing problems in a separate section at the end, or leave out the ones that are not fatal. Never mix them into the findings the author has to fix.
* Before re-reviewing, read the author's reply comments. Do not re-raise items they declined on scope grounds.
* State a finding's consequence exactly: distinguish "the value is lost" from "the shortcut is inert but the value still saves".
* Do not report a rare corner case as blocking when fixing it needs new state; mark it as a known limit the author may leave unfixed.
* Treat growth across review rounds as a finding: if the latest commits add more state than the original fix, say so instead of asking for more handling.

## Localization (`src/lang/*.rs`)

Each file is a `HashMap<key, translation>`. Layout:

* `template.rs` is the master list of every key. **Never edit it** as part of translation work.
* `en.rs` holds only the keys whose English display text differs from the key itself.
* Every other file (`de.rs`, `fr.rs`, …) carries the full key set; an untranslated entry has an empty value: `("key", "")`.
* `it.rs` is maintained by hand by its translator. Never fill or change its entries; when adding new keys, append them to it with `""` and leave the translation to the maintainer.

### Finding the English source for a key

When filling an empty entry, determine the source English text with this rule:

* If `key` exists in `en.rs` **with a non-empty value**, that value is the source text (look it up in `en.rs`).
* Otherwise the **key string itself is the source text** (the key is already plain English).

Then translate that source into the file's target language (infer the language from the file's existing non-empty entries / filename).

### Translation hygiene

* Only fill empty values. Never change keys, and never touch existing non-empty translations.
* Preserve placeholders (`{}`) and escape sequences (`\n`, `\"`) exactly as in the source.
* Do not translate brand or technical tokens: `RustDesk`, `Socks5`, `TLS`, `UAC`, `Wayland`, `X11`, `TCP`, `UDP`, `2FA`, `RDP`, `D3D`, etc.
* Copy URL values (e.g. `doc_*` keys) verbatim from `en.rs`.

### Adding new keys (feature work)

* New English-text keys use sentence case, not Title Case: `Use ID whitelisting`, **not** `Use ID Whitelisting`. Acronyms (ID, IP, 2FA…) stay uppercase. Legacy Title-Case keys (e.g. `Use IP Whitelisting`) stay as-is — do not rename them.
* Since the key itself is the English display text, a sentence-case key usually needs **no** `en.rs` entry; add one only when the display text must differ from the key (e.g. `*_tip` keys).
* Append each new key to `template.rs` (with `""`) and to every `src/lang/*.rs` file (translated, or `""` if unsure; always `""` for `it.rs`), at the end of the list.
