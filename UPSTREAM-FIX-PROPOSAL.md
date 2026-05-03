# The Console-Allocation Flash: Problem Statement and Upstream Fix Proposal

This document describes a class of bug that has been independently reported by users of three different toolchains (Anthropic Claude Code, OpenClaw, and the Manor of MeeA project), all manifesting as the same symptom — a brief console window flash that steals focus from the user's foreground application — and traces it back to a single shared root cause in the Windows process-creation API surface.

It then proposes three layered fixes, ordered from most upstream (Windows source) to least (the Anthropic SDK), so a maintainer at any layer can act on the one closest to them.

The proposal is meant to be read by:

- A Microsoft engineer with commit access to the Windows source tree (kernel32 / CSRSS / conhost)
- A Node.js core maintainer with commit access to libuv and `src/process_wrap.cc`
- An Anthropic SDK maintainer with commit access to `claude-agent-sdk-typescript`

The goal is to eliminate the need for the per-application native launcher workaround that this directory ships (see `README.md`).

---

## 1. Symptom

A daemon, service, or background process spawns a console-subsystem child binary on Windows. The child runs and exits normally. But during the brief window between **process creation** and the child's first instruction, a console window flashes onto the user's screen — visible for somewhere between 16 ms and ~200 ms — and during that flash, **focus is stolen from whatever application the user was using**. Full-screen games drop out of exclusive mode. Typed keystrokes are mis-routed. Video players lose focus. The user notices.

The flash happens even when:

- `windowsHide: true` is passed to Node's `child_process.spawn` (this only sets `STARTF_USESHOWWINDOW + SW_HIDE`, which hides the window *after* it has already been created and shown)
- `detached: true` is also set (this only sets `CREATE_NEW_PROCESS_GROUP`, which has nothing to do with console window allocation)
- The child binary is not actually being interacted with — it's headless, just spawned for its stdout

It does **not** happen when the parent has its own console attached (e.g. spawn from a terminal). The bug is conditional on the parent being **console-less** — which is the normal case for any service, daemon, or GUI-subsystem application.

---

## 2. Evidence: independent reports of the same root cause

The same problem has been reported across at least three unrelated projects and remains unresolved upstream:

| Issue | Project | State | What the reporter saw |
|---|---|---|---|
| [`nodejs/node#21825`](https://github.com/nodejs/node/issues/21825) | Node.js | Open, untriaged | `windowsHide: true` interacts incorrectly with `detached: true` — the hide is ignored on detached children |
| [`anthropics/claude-code#19012`](https://github.com/anthropics/claude-code/issues/19012) | Anthropic Claude Code | **Closed as not planned** | Hooks flash a visible console window, breaking focused work |
| [`anthropics/claude-agent-sdk-typescript#103`](https://github.com/anthropics/claude-agent-sdk-typescript/issues/103) | Anthropic SDK | Open | The SDK should expose `windowsHide` to consumers |
| [`openclaw/openclaw#40340`](https://github.com/openclaw/openclaw/issues/40340), [`#44693`](https://github.com/openclaw/openclaw/issues/44693), [`#72279`](https://github.com/openclaw/openclaw/issues/72279), [`#10933`](https://github.com/openclaw/openclaw/issues/10933) | OpenClaw | Multiple open | Same console-flash class, different invocation paths |

The Anthropic case is the most informative signal: the upstream maintainer **closed the bug as not planned**, which means the application-level fix isn't coming. That pushes the fix burden onto either Node.js, libuv, or Windows itself.

---

## 3. Root cause

The Windows console subsystem allocates a console for a child process at one of three moments, controlled by flags passed to `CreateProcessW`:

| `dwCreationFlags` bit | Behavior |
|---|---|
| (default — no flag set) | Inherit parent's console if it has one. **If parent has no console, allocate a fresh one and show its window.** |
| `DETACHED_PROCESS` (0x00000008) | Don't inherit parent's console. Don't allocate one either. The child has no console at all — `GetStdHandle` returns invalid handles unless overridden via `STARTUPINFO.hStdInput/Output/Error`. |
| `CREATE_NO_WINDOW` (0x08000000) | Allocate a console for stdio (so `printf`, `WriteFile(GetStdHandle(...))` work) but **do not create a visible window for it**. |

Node's `child_process.spawn` exposes the `windowsHide` option, which is **not** any of the above. It maps to `STARTUPINFO.dwFlags |= STARTF_USESHOWWINDOW` and `STARTUPINFO.wShowWindow = SW_HIDE`. This is the same mechanism a normal Win32 GUI app uses to ask its main window to start hidden — but the console window is owned by `conhost.exe`, not by the child process, and the `wShowWindow` field is honored *after* the console has already been created and shown by CSRSS. The window therefore appears, gets a `WM_SHOWWINDOW(FALSE)` message, and disappears. That round-trip is the flash.

Similarly, `detached: true` in Node maps to `CREATE_NEW_PROCESS_GROUP` (for signal isolation), not `DETACHED_PROCESS`. Different flag, different bit, different meaning. The naming collision between the Win32 flag and the Node option is unfortunate.

`CREATE_NO_WINDOW` is the only flag that prevents the visible-creation-then-hide round-trip. It tells CSRSS at console-allocation time that no window should be associated with the new console, so no window-creation happens at all. **Node's `child_process.spawn` does not expose this flag.** There is no option name, no env var, no internal path — the user has to write a native launcher (in C, Rust, Zig, etc.) that calls `CreateProcessW` directly.

That is the root cause. The Windows API has the right primitive. The Node.js wrapper does not surface it. The application layer cannot fix the bug without dropping out of Node entirely.

---

## 4. Proposed fixes, ordered by how upstream they live

### 4.1 Windows source (most upstream — and the only fix that closes this **without requiring any wrapper-layer changes**)

This is the path a Microsoft engineer with Windows source access can land unilaterally. Node, Python's `subprocess`, .NET's `Process.Start`, Go's `exec.Cmd`, every Electron app, every PM2-supervised service, every IDE language-server — they all already pass `STARTF_USESHOWWINDOW + SW_HIDE` (or its language-specific equivalent) when the developer asks for "hidden." The fix is to make that hint actually mean what every caller already thinks it means.

#### 4.1.1 Where the bug lives in the Windows source

The bug is a **timing bug in the console-allocation handoff**, not a missing primitive. Walk the lifecycle:

1. Caller invokes `CreateProcessW` with `dwCreationFlags=0` (no `CREATE_NO_WINDOW`, no `DETACHED_PROCESS`), `STARTUPINFO.dwFlags |= STARTF_USESHOWWINDOW`, `wShowWindow = SW_HIDE`.
2. `kernel32!CreateProcessInternalW` → `ntdll!NtCreateUserProcess` materializes the child process object.
3. Because the child is console-subsystem (per its PE header) and the parent has no console, the kernel signals CSRSS to allocate one. CSRSS launches `conhost.exe` (or attaches an existing instance, depending on Windows build).
4. **conhost creates the console window with `WS_VISIBLE` set** — this is where the flash is born. The window is materialized, the DWM composes it, the user sees it.
5. The child process begins executing. Its CRT (or its hand-rolled startup code) calls `GetStartupInfoW`, reads `STARTF_USESHOWWINDOW + SW_HIDE`, and applies it via `ShowWindow(GetConsoleWindow(), SW_HIDE)`.
6. The window disappears. Total visible duration: 16–200 ms depending on hardware and CSRSS load. **That is the flash.**

The `wShowWindow` hint is plumbed to the wrong consumer — the child's own startup code — when it should be plumbed to **conhost's window creation path**, before step 4 materializes a visible window.

#### 4.1.2 Where to patch

conhost is open-source as part of [`microsoft/terminal`](https://github.com/microsoft/terminal) (the OpenConsole project). The relevant code lives under `src/host/` and `src/interactivity/win32/`. Two functions are the patch site:

- **`src/host/srvinit.cpp` — `ConsoleAllocateConsole` / `ConsoleEstablishHandoff`**: this is where conhost receives the console-allocation request from CSRSS, including the parent process's `STARTUPINFOW`. Today the `wShowWindow` value is parsed but only used to set the **default** show-state hint passed to `ShowWindow` later — not to control initial window creation. Plumb a new bit through the `CONSOLE_SERVER_MSG` / `CONSOLE_API_MSG_L1_BASE` packet so conhost knows at creation time whether to suppress the initial `WS_VISIBLE`.

- **`src/interactivity/win32/windowproc.cpp` — `Window::_CreateWindow`** (or the equivalent in current source; the function that calls `CreateWindowExW` with the `WS_OVERLAPPEDWINDOW | WS_VISIBLE` style mask): when the propagated hint is `SW_HIDE`, drop `WS_VISIBLE` from the style mask. Then in `Window::ActivateAndShowWindow` (the post-create activation path), early-return if the hint is `SW_HIDE` — never call `ShowWindow(SW_SHOWDEFAULT)`.

These two edits cover the entire console-allocation lifetime. The window is born hidden, stays hidden until something explicitly calls `ShowWindow(SW_SHOW)`, and the user sees nothing.

The CSRSS-side change (forwarding `STARTUPINFO.wShowWindow` into the console-allocation packet) is the one piece that lives in the **closed-source** Windows tree (under `windows/core/console/server/` or wherever the current CSRSS console driver sits). That's the part you'd land internally; the conhost-side consumption can land in the public OpenConsole repo as a PR.

#### 4.1.3 Backward-compatibility risk

Low. The current behavior — flash-then-hide — is no application's intended outcome. Three risk categories to think through:

| Hypothetical caller | Behavior today | Behavior after fix | Concern? |
|---|---|---|---|
| App passes `SW_HIDE` and never wants the window visible (the common case — every Node `windowsHide: true` caller, every service, every cron job) | Flashes, then hidden | Never shown | **Pure win.** This is what they all wanted. |
| App passes `SW_HIDE`, then later calls `ShowWindow(GetConsoleWindow(), SW_SHOW)` | Flashes, hidden, shown | Never shown initially, then shown | Functionally equivalent. The user just sees the window appear once instead of twice. |
| App passes `SW_HIDE` and depends on a brief visible artifact for screen-scraping or window-enumeration | Flashes, hidden | Never shown | Theoretical; no known caller. |
| Automation tool waits on `WaitForInputIdle` for the console window to be ready | Window exists, just hidden | Window exists, just hidden | Unchanged — the window is created either way; only `WS_VISIBLE` differs. |

The third row is the only real concern, and it's hypothetical. The standard mitigation for cases like this in the Windows source tree is a Group Policy / registry escape hatch:

```
HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Console
    HonorStartupShowHide  REG_DWORD  (default: 1; set to 0 to revert)
```

Combined with a Windows Insider preview ring shipping the change first, this is well within the standard backcompat envelope for a CSRSS / conhost change.

#### 4.1.4 Two-PR rollout strategy

The fix splits cleanly along the OSS/internal boundary of the Windows console subsystem. Landing it as **two independently-mergeable PRs** rather than one cross-tree check-in is the right shape, because the two trees ship on different cadences (the public OpenConsole repo is decoupled from the inbox-Windows servicing branches), and decoupling lets reviewers evaluate the consumer-side behavior change separately from the producer-side packet-format change.

##### PR 1 — Public, [`microsoft/terminal`](https://github.com/microsoft/terminal): consume the hint in conhost

**Scope**: ~50 lines across two files in the OpenConsole tree.

**Files touched**:

- `src/host/srvinit.cpp` — extend the per-console `CONSOLE_INFORMATION` (or its current equivalent) with a new `bool fSuppressInitialShow` field. Populate it during `ConsoleAllocateConsole` / `ConsoleEstablishHandoff` from the new bit in the CSRSS handoff packet (the bit added by PR 2; reads as `false` until PR 2 lands, which preserves today's behavior).
- `src/interactivity/win32/window.cpp` — in the `Window::_CreateWindow` path, drop `WS_VISIBLE` from the style mask when `fSuppressInitialShow` is `true`. In `Window::ActivateAndShowWindow` (or its current name; grep for the post-create `ShowWindow` call site), early-return when `fSuppressInitialShow` is `true` so the initial `SW_SHOWDEFAULT` never fires.

**Tests added** (in `src/host/ut_host/`):

- Unit test: synthesize a `CONSOLE_INFORMATION` with `fSuppressInitialShow = true`, drive `Window::_CreateWindow`, assert the resulting style mask has `WS_VISIBLE` cleared.
- Unit test: same setup, assert `Window::ActivateAndShowWindow` does not call `ShowWindow(SW_SHOW*)`.

**Behavior in isolation** (PR 1 merged, PR 2 not yet): zero observable change. The new field is always `false` because nothing populates it, so every code path reduces to today's behavior. **This is the property that makes the two-PR split safe.**

**Reviewers**: OpenConsole maintainers. The change is well-scoped to the conhost rendering path; no cross-cutting concerns.

##### PR 2 — Internal, Windows source tree: forward the hint from CSRSS

**Scope**: ~30 lines, lives entirely inside the closed-source Windows tree.

**Files touched** (paths drift across servicing branches; current locations approximate):

- `windows/core/console/server/srvinit.cxx` (or wherever the CSRSS-side console-allocation entrypoint lives — grep for the construction of `CONSOLE_SERVER_MSG`). When CSRSS receives the new-console request from `kernel32!CreateProcessInternalW`, the parent process's `STARTUPINFOW` is already in scope. Read `dwFlags & STARTF_USESHOWWINDOW` and `wShowWindow == SW_HIDE`; if both are set, set the new flag bit on the outgoing handoff packet to conhost.
- The packet definition itself (in the CSRSS↔conhost ABI header — search for `CONSOLE_API_MSG` / `CD_IO_SERVER_INFORMATION` or its current name). Add a single bit to an existing flags field rather than versioning the packet — Windows convention is to extend in place when one bit suffices, and there's room.

**Tests added**: internal Windows test infrastructure equivalent to the integration test in §4.1.5 — spawn `cmd.exe /c exit 0` from a GUI-subsystem test harness with `STARTF_USESHOWWINDOW + SW_HIDE`, watch for top-level windows owned by the child PID via `EnumWindows`, assert zero windows at every sample point across the spawn-to-exit interval.

**Behavior in isolation** (PR 2 merged but PR 1 not yet, only possible if servicing-branch ordering reverses the public release): the new bit is set on the outgoing packet but conhost doesn't read it, so behavior is unchanged. Forward-compatible by design.

**Reviewers**: CSRSS / kernel32 owners. Slightly heavier review surface than PR 1 because anything touching the CSRSS handoff packet has historical sensitivity, but the change is one bit in an existing flags field — about as small as a CSRSS ABI change can be.

##### Sequencing

The PRs are commutative — either order works because of the always-`false`-until-populated property of the conhost field. But the recommended order is **PR 1 first, then PR 2**:

1. **Land PR 1 in `microsoft/terminal` first.** It's pure refactor in isolation (no observable behavior change), so it can sail through OpenConsole review on its own merits without coupling to the Windows servicing schedule. Once merged, future builds of OpenConsole that get pulled into the Windows tree carry the consumer-side plumbing.
2. **Land PR 2 in the Windows tree once PR 1 has flowed inbox.** This is the moment where the two halves connect and the user-visible behavior change ships. The Windows-tree change reviewer can verify against the already-present consumer-side code rather than against an unmerged dependency.

This sequencing also means that if PR 2 hits an unexpected backcompat blocker during review (the hypothetical "depends on the flash" caller in row 3 of the §4.1.3 risk table), PR 1 can still merge and stay merged with zero observable consequence. The conhost code becomes ready and waits patiently for the producer side.

##### Servicing branch / OS version targeting

The fix is small and self-contained enough to be a candidate for backport to in-support Windows servicing branches (Win 11 23H2, 24H2, and Win 10 22H2 if the in-support window still applies at merge time). The forward-compat property of PR 1 (zero observable behavior in isolation) and the single-bit nature of PR 2 are exactly the profile servicing review prefers.

For an LTSC / Server SKU, the Group Policy / registry escape hatch from §4.1.3 (`HonorStartupShowHide`) is the standard "give enterprise admins a knob" hedge — almost certainly required by the servicing review board for any console-subsystem behavior change, regardless of how minor.

##### What this rollout costs the ecosystem

Zero. **No Node-side, libuv-side, .NET-side, Python-side, Go-side, or Rust-side change is required.** Every wrapper that already exposes a `windowsHide`-equivalent option (which is all of them — it's the single most-asked-for spawn option in every language's process API) becomes flash-free the moment the user installs the Windows update that carries both PRs.

Stated differently: this is the only fix in the proposal where the *ecosystem doesn't have to do anything*. The Node.js fix in §4.2 and the SDK fix in §4.3 each require every downstream consumer to adopt a new option name across a major version boundary — years of latency before users see relief. The Windows-side fix is the one where users install a Tuesday update and the bug is gone everywhere on their machine the next day.

#### 4.1.5 Test plan inside Windows

1. **Unit test in `src/host/ut_host/`**: synthesize a `STARTUPINFOW` with `STARTF_USESHOWWINDOW + SW_HIDE`, drive a fake `ConsoleAllocateConsole` call, assert `_CreateWindow` is called with a style mask that does not include `WS_VISIBLE`.
2. **Integration test on a real Windows VM**: spawn `cmd.exe /c exit 0` from a console-less parent (a small GUI-subsystem test harness) with `STARTF_USESHOWWINDOW + SW_HIDE`. Use `EnumWindows` from a sibling watcher process to enumerate top-level windows owned by `cmd.exe`'s PID at 1ms intervals across the full spawn-to-exit interval. **Assertion: zero windows at every sample point.** This is the test the entire ecosystem has been wishing existed.
3. **Manual sign-off** on a Windows machine running an Electron app, a PM2 daemon, and a Node-based agent framework (Claude Code is a good representative). Watch the screen during heavy spawning under load. Confirm: no flashes.

### 4.2 Node.js / libuv (parallel path; smaller blast radius if Windows lands first)

### 4.2 Node.js / libuv (most leverage, smallest patch)

This is the highest-leverage fix. Node already has the abstraction (`windowsHide`); it is simply not wired to the right Win32 flag for the console-less-parent case.

The change lives in two files:

- `deps/uv/src/win/process.c` — the `uv_spawn` implementation that builds the `STARTUPINFOW` and calls `CreateProcessW`. The `flags` field passed to `CreateProcessW` is computed near the top of `uv_spawn`. Adding `CREATE_NO_WINDOW` is a one-line OR.
- `lib/internal/child_process.js` and `src/process_wrap.cc` — propagate a new option (call it `windowsHide` strict mode, or a new `windowsCreateNoWindow: true`) from JavaScript through C++ to libuv.

The minimal patch:

```c
// deps/uv/src/win/process.c
if (options->flags & UV_PROCESS_WINDOWS_HIDE_CONSOLE) {
    process_flags |= CREATE_NO_WINDOW;
}
```

```cpp
// src/process_wrap.cc — add in ParseStdioOptions or equivalent
if (js_options->Get("windowsCreateNoWindow")->BooleanValue()) {
    options.flags |= UV_PROCESS_WINDOWS_HIDE_CONSOLE;
}
```

```js
// lib/child_process.js — JSDoc + pass-through
// options.windowsCreateNoWindow {boolean}
//   On Windows, sets CREATE_NO_WINDOW on the underlying CreateProcess
//   call. Prevents console-allocation flash for console-subsystem
//   children spawned from console-less parents (services, daemons).
//   Default: false. Implies windowsHide: true.
```

Behavior contract:

- `windowsCreateNoWindow: true` implies `windowsHide: true` (you cannot "show" a console that was never allocated a window).
- It is a no-op on POSIX platforms.
- It is a no-op when `stdio` is set to `'inherit'` and the parent has a console (the child inherits that console; no new allocation happens).
- It supersedes the existing `windowsHide` flag when both are set.

This is a ~30 line change across libuv + Node core. It would let every Node program — Claude Code, OpenClaw, Manor of MeeA, every Electron app, every Node service under `node-windows` or PM2 — solve the problem with a single option.

The upstream issues `nodejs/node#21825` and `anthropics/claude-agent-sdk-typescript#103` would close on landing.

### 4.3 Anthropic SDK / Claude Code (least upstream, but unblocks the most users immediately)

If the Node-core fix is too far out, the fastest user-facing improvement lives in Anthropic's stack. Two changes:

**4.3.1** — When `claude-agent-sdk-typescript` spawns subprocesses (hooks, MCP servers, child Claude instances), it should call `child_process.spawn` with `windowsHide: true` on Windows by default. This won't fully eliminate the flash (because `windowsHide` is post-creation), but it reduces the visible duration.

**4.3.2** — Once Node ships `windowsCreateNoWindow`, the SDK should adopt it the same release. Until then, the SDK could ship its own bundled native launcher (essentially what this `tools/silent-spawn/` directory does) and route Windows spawns through it. That is a vendoring decision — they may judge the binary maintenance load not worth it. The Manor of MeeA project chose to vendor; OpenClaw and Anthropic both currently choose not to.

The closure of `anthropics/claude-code#19012` as "not planned" suggests Anthropic considers this a Microsoft / Node problem, not theirs. That is a defensible position — the *primitive* is missing two layers down — but it leaves their users carrying the fix.

---

## 5. Why this matters

This is a small bug with an outsized blast radius. Every Node-based developer tool that spawns child processes from a non-terminal context — desktop Electron apps, IDE plugins, language servers, agent frameworks like Claude Code and OpenClaw, autonomous daemons like the Manor of MeeA — runs into it. The workaround (a bundled native binary) is feasible for projects with a Rust or C build pipeline, infeasible for pure-JS projects, and friction-laden for end users on every platform that isn't the build platform.

Fixing it once at the Node.js layer would close at least four open or closed-as-not-planned issues across the ecosystem and remove the need for projects to ship per-application launchers. Fixing it at the Windows layer would close it for every wrapper, in every language, on every Windows machine that gets the update — but on a much longer timeline.

The cheapest path is the Node.js patch in §4.2. If a Node maintainer is reading this and wants to take it, the Manor of MeeA project's launcher source at [`tools/silent-spawn/src/main.rs`](src/main.rs) is a reference implementation of exactly what `CREATE_NO_WINDOW` should do when surfaced through `child_process.spawn`. It is ~200 lines of Rust, MIT-licensed once published, and serves as a behavioral spec for the test suite.

---

## 6. Test plan for the Node.js fix

A regression test for the `windowsCreateNoWindow` option needs to verify the absence of a console flash, which is hard to assert programmatically (the flash is sub-frame and visual). Two approximations:

**6.1 Process-tree assertion.** Spawn a console-subsystem child with `windowsCreateNoWindow: true`. Use `EnumWindows` (via a small Node addon or PowerShell helper) to enumerate top-level windows owned by the child's PID immediately after spawn. Assert: zero windows.

**6.2 PE-subsystem cross-test.** Spawn `cmd.exe /c exit 0` four ways:
- without any options (baseline; window allocates and persists until exit)
- with `windowsHide: true` (window allocates, then hides — window count goes from 1 to 0)
- with `windowsCreateNoWindow: true` (window count is 0 throughout)
- on POSIX (no-op; just verify exit code 0)

The window count for the third case must be 0 at every sample point in the spawn-to-exit interval.

**6.3 Manual sign-off**. The CI test cannot fully verify "no flash" because the flash is a perceptual phenomenon. A maintainer with a Windows machine should run the daemon-under-PM2 scenario described in the Manor of MeeA's `specs/010-silent-launcher/quickstart.md` and confirm visually. This is the same sign-off that Anthropic, OpenClaw, and Manor users have all been doing manually — once the Node fix lands, this becomes a one-time pre-merge check rather than a per-application burden.

---

## 7. Summary

The bug: `child_process.spawn` on Windows cannot suppress the console-allocation flash for console-subsystem children spawned from console-less parents.

The root cause: Node doesn't surface `CREATE_NO_WINDOW`. `windowsHide` only sets the post-creation `SW_HIDE` hint, which is too late.

The fix, in order of upstream-ness:

1. **Windows source** — make `STARTF_USESHOWWINDOW + SW_HIDE` race-free at console-allocation time. Hardest, slowest, fixes every wrapper.
2. **Node.js / libuv** — add `windowsCreateNoWindow: true` option on `child_process.spawn`. ~30 line patch. Closes 4+ ecosystem issues.
3. **Anthropic SDK** — set `windowsHide: true` by default; adopt `windowsCreateNoWindow` when Node ships it.

The Manor of MeeA project's `tools/silent-spawn/` exists only because none of these fixes have happened. If §4.2 lands in Node 22.x or 24.x, this directory becomes deletable.
