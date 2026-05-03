# silent-spawn

A tiny GUI-subsystem Windows launcher that spawns a console-subsystem child process with the `CREATE_NO_WINDOW` flag — the only Win32 flag that **fully prevents console allocation** instead of hiding the console after it has already been created.

If you're spawning `cmd.exe`, `node.exe`, `python.exe`, `claude.exe`, a hand-written CLI, or any other console-subsystem binary from a parent that has no console of its own — a Windows service, a PM2-forked Node daemon, an Electron host process, a scheduled task, an IDE language server — and you're seeing a brief console window flash that steals focus from the user's foreground app, **this is the tool that fixes it without requiring you to leave your runtime**.

```
silent-spawn.exe <stdout-file> <stderr-file> <child-bin> [child-args...]
```

The launcher itself is GUI-subsystem so spawning it doesn't flash either. Child stdout/stderr are redirected to the files you pass; child stdin reads from `NUL`. The launcher waits for the child, then exits with the child's exit code.

---

## Why this exists

This is a problem with at least four open or closed-as-not-planned upstream issues across three unrelated projects:

- [`nodejs/node#21825`](https://github.com/nodejs/node/issues/21825) — `windowsHide: true` interacts incorrectly with `detached: true`
- [`anthropics/claude-code#19012`](https://github.com/anthropics/claude-code/issues/19012) — closed as not planned: hooks flash a visible console window
- [`anthropics/claude-agent-sdk-typescript#103`](https://github.com/anthropics/claude-agent-sdk-typescript/issues/103) — SDK should expose `windowsHide`
- [`openclaw/openclaw#40340`](https://github.com/openclaw/openclaw/issues/40340), [`#44693`](https://github.com/openclaw/openclaw/issues/44693), [`#72279`](https://github.com/openclaw/openclaw/issues/72279), [`#10933`](https://github.com/openclaw/openclaw/issues/10933) — same problem class

The root cause is the same in every report: **Windows allocates the console window first and hides it second.** `STARTF_USESHOWWINDOW + SW_HIDE` (which is what Node's `windowsHide: true` translates to) is applied *after* the console window has already been created and shown by `conhost`. The result is a 16–200 ms flash that's enough to drop full-screen apps out of exclusive mode, swap focus, and mis-route keystrokes.

`CREATE_NO_WINDOW` (0x08000000) is the only flag that prevents the visible-creation-then-hide round-trip. It tells CSRSS at console-allocation time that no window should be associated with the new console, so no window-creation happens at all. **Node's `child_process.spawn` does not surface this flag.** Same for most other language wrappers. There is no option name, no env var — the only way to set it is to call `CreateProcessW` directly. That's what this launcher does.

For a detailed root-cause analysis and a proposed two-PR fix that would land this at the Windows source level (and make this binary unnecessary), see [`UPSTREAM-FIX-PROPOSAL.md`](./UPSTREAM-FIX-PROPOSAL.md).

---

## Install

A prebuilt binary is committed at `bin/win32-x64/silent-spawn.exe` — ~110 KB, GUI-subsystem, MSVC build, no runtime dependencies beyond the Universal C Runtime that ships in every supported Windows release. You can use it as-is.

To build from source on Windows:

```powershell
winget install Rustlang.Rustup
# Open a fresh shell so cargo / rustc are on PATH
.\build.ps1
```

`build.ps1` tries the `x86_64-pc-windows-gnu` target first (smaller binary, no MSVC runtime dependency). If the GNU linker isn't available, it falls back to `x86_64-pc-windows-msvc` (which is what you get by default with `winget install Rustlang.Rustup`).

To cross-compile from Linux/macOS:

```bash
# macOS:  brew install mingw-w64
# Debian: sudo apt install mingw-w64
./build-cross.sh
```

---

## CLI contract

```
silent-spawn.exe <stdout-file> <stderr-file> <child-bin> [child-args...]
```

| Argument | Meaning |
|---|---|
| `<stdout-file>` | Absolute or relative path. The launcher creates this file (truncating if it exists), and the child's stdout writes to it via an inherited handle. |
| `<stderr-file>` | Same as `<stdout-file>` but for the child's stderr. |
| `<child-bin>` | Absolute path to the executable to spawn. The launcher does no PATH lookup — pass the resolved path. |
| `[child-args...]` | Forwarded to the child verbatim. The launcher re-quotes them per the documented MS argument-quoting algorithm before passing to `CreateProcessW`. |

### Exit codes

- **`0..=999`** — the child's exit code, forwarded verbatim. Clamped at the top end so it doesn't collide with launcher errors.
- **`1000`** — launcher-internal error (e.g., couldn't open stdout/stderr file, `CreateProcessW` failed). When this happens the launcher writes a single diagnostic line of the form `[silent-spawn] <description>: <Win32 GetLastError code>` to the stderr file (best effort) before exiting.

Callers should treat `exit_code >= 1000` AND a stderr file beginning with `[silent-spawn] ` as a launcher failure; everything else as a normal child exit.

### Stdin

The child's stdin reads from `NUL`. The launcher does not pipe its own stdin through. (If you need to pipe stdin, this isn't the right tool — use a regular `CreateProcessW` with explicit pipe handles. The flash-suppression cost-of-doing-business is that stdio is file-based, not pipe-based.)

---

## Usage from Node.js

```js
import { spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, unlinkSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { nanoid } from 'nanoid'; // or any unique-id source

function silentSpawn({ launcher, bin, args = [], cwd, env, timeoutMs = 60000 }) {
  return new Promise((resolve, reject) => {
    const id = nanoid();
    const outPath = join(tmpdir(), `silent-spawn-${id}.out`);
    const errPath = join(tmpdir(), `silent-spawn-${id}.err`);

    const child = spawn(
      launcher,
      [outPath, errPath, bin, ...args],
      {
        cwd,
        env,
        windowsHide: true,
        stdio: ['ignore', 'ignore', 'ignore'],
      },
    );

    const timer = setTimeout(() => {
      child.kill('SIGKILL');
      reject(new Error('TIMEOUT'));
    }, timeoutMs);

    child.on('error', (err) => {
      clearTimeout(timer);
      try { unlinkSync(outPath); unlinkSync(errPath); } catch {}
      reject(err);
    });

    child.on('close', (exitCode) => {
      clearTimeout(timer);
      let stdout = '', stderr = '';
      try { stdout = readFileSync(outPath, 'utf8'); } catch {}
      try { stderr = readFileSync(errPath, 'utf8'); } catch {}
      try { unlinkSync(outPath); unlinkSync(errPath); } catch {}

      if (exitCode >= 1000 && stderr.startsWith('[silent-spawn] ')) {
        reject(new Error(`launcher failure: ${stderr.split('\n')[0]}`));
        return;
      }
      resolve({ exitCode, stdout, stderr });
    });
  });
}

// Example:
const { exitCode, stdout } = await silentSpawn({
  launcher: 'C:\\path\\to\\silent-spawn.exe',
  bin: 'C:\\Users\\you\\.bin\\node\\node.exe',
  args: ['-e', 'console.log("hello from silent child")'],
});
```

The full reference implementation that this README's example is distilled from lives in production at the [Manor of MeeA](https://github.com/jordanvdk/MeeA) project — search `src/lib/silent_spawn.win32.js` in that repo for the complete pattern, including the cmd-vs-exe branching, `LAUNCHER_MISSING` detection, and `LAUNCHER_FAILURE` plumbing.

---

## Usage from Python

```python
import os, subprocess, tempfile, uuid

def silent_spawn(launcher, bin_, args=(), cwd=None, env=None, timeout=60.0):
    uid = uuid.uuid4().hex
    out_path = os.path.join(tempfile.gettempdir(), f'silent-spawn-{uid}.out')
    err_path = os.path.join(tempfile.gettempdir(), f'silent-spawn-{uid}.err')
    try:
        proc = subprocess.run(
            [launcher, out_path, err_path, bin_, *args],
            cwd=cwd,
            env=env,
            timeout=timeout,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            creationflags=subprocess.CREATE_NO_WINDOW,  # belt-and-suspenders
        )
        with open(out_path, 'r', encoding='utf-8', errors='replace') as f:
            stdout = f.read()
        with open(err_path, 'r', encoding='utf-8', errors='replace') as f:
            stderr = f.read()
        return {'exit_code': proc.returncode, 'stdout': stdout, 'stderr': stderr}
    finally:
        for p in (out_path, err_path):
            try: os.unlink(p)
            except FileNotFoundError: pass
```

Note: Python's `subprocess.CREATE_NO_WINDOW` *does* exist (it's exposed on the `subprocess` module), so Python users can often skip the launcher entirely. The launcher is still useful for Python when the child process spawn happens deep in a third-party library that doesn't surface `creationflags`.

---

## What this isn't

- **Not a process supervisor.** The launcher waits for one child and exits. It doesn't restart, daemonize, or detach. Use NSSM / PM2 / systemd-equivalent for that.
- **Not a security boundary.** The child runs with the same token, integrity level, and credentials as the launcher, which runs as the original parent. There is no sandboxing.
- **Not a stdin pipe.** Child stdin is `NUL`. If you need to pipe stdin to the child, you need a different approach (probably a small PowerShell wrapper, or a fork of this binary that opens a named pipe).
- **Not magic.** The launcher uses a fully documented Win32 flag (`CREATE_NO_WINDOW`, [MSDN](https://learn.microsoft.com/en-us/windows/win32/procthread/process-creation-flags)). It's just packaging the flag in a form that Node, .NET, Go, and other runtimes can reach.

---

## Verifying the binary

After build, confirm the binary is GUI-subsystem (otherwise spawning *it* would allocate a console and we'd be back to square one):

```powershell
dumpbin /headers bin\win32-x64\silent-spawn.exe | findstr /i SUBSYSTEM
# Expect a line containing "Windows (GUI)" or "WINDOWS"
```

Then a smoke test:

```powershell
$out = "$env:TEMP\silent-spawn-smoke.out"
$err = "$env:TEMP\silent-spawn-smoke.err"
.\bin\win32-x64\silent-spawn.exe $out $err C:\Windows\System32\cmd.exe /c "echo hello"
# Expect: zero visible windows, exit code 0, $out contains "hello"
Get-Content $out
Remove-Item $out, $err
```

---

## The long-term goal: make this obsolete

This binary exists because Windows applies `STARTF_USESHOWWINDOW + SW_HIDE` at the wrong moment in the console-allocation lifecycle. [`UPSTREAM-FIX-PROPOSAL.md`](./UPSTREAM-FIX-PROPOSAL.md) describes a two-PR strategy — one in the public [`microsoft/terminal`](https://github.com/microsoft/terminal) repo (~50 lines in conhost) and one in the internal Windows source tree (~30 lines in CSRSS) — that would fix the root cause for every wrapper in every language without any ecosystem-wide migration.

If a Microsoft engineer with Windows source access is reading this and wants to take the fix, the source in `src/main.rs` is the reference for what the Win32 flag is *meant* to do. It can serve as the behavioral spec for the regression test (~250 lines of Rust, MIT-licensed).

If that fix lands, this repo can be archived. Until then, here it is.

---

## License

MIT — see [`LICENSE`](./LICENSE).
