// silent-spawn — console-less Windows process launcher.
//
// Spawns a console-subsystem child via CreateProcessW with CREATE_NO_WINDOW so
// no console window is allocated, even when the parent process has none of its
// own (e.g. a Windows service, a PM2-forked Node daemon, an Electron-host
// process). The launcher itself is GUI-subsystem so spawning it doesn't flash
// either.
//
// Invocation:
//     silent-spawn.exe <stdout-file> <stderr-file> <child-bin> [child-args...]
//
// Behavior:
//   - Child stdout/stderr redirected to the caller-supplied files (created
//     fresh each invocation, truncated if they exist).
//   - Child stdin reads from NUL.
//   - Launcher waits for the child to exit, then exits with the child's exit
//     code, clamped to 0..=999 so it doesn't collide with the launcher's
//     reserved error code 1000 ("launcher failed before/during CreateProcessW").
//   - On launcher-internal failure, writes a single line of the form
//     "[silent-spawn] <description>: <Win32 GetLastError code>" to the stderr
//     file (best effort) and exits 1000.
//
// See README.md for context (the Win32 / Node ecosystem bug this works around)
// and UPSTREAM-FIX-PROPOSAL.md for the layered fix proposal that would make
// this binary unnecessary.

#![windows_subsystem = "windows"]

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write;
use std::iter::once;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{
    CreateFileW, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, WaitForSingleObject, INFINITE, PROCESS_CREATION_FLAGS,
    PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};

const CREATE_NO_WINDOW: u32 = 0x08000000;
const EXIT_LAUNCHER_ERROR: i32 = 1000;

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.len() < 3 {
        // No stderr-file path is known yet — no place to write a diagnostic.
        std::process::exit(EXIT_LAUNCHER_ERROR);
    }

    let stdout_path = PathBuf::from(&args[0]);
    let stderr_path = PathBuf::from(&args[1]);
    let child_parts: &[OsString] = &args[2..]; // [bin, ...child_args]

    let exit_code = match run(&stdout_path, &stderr_path, child_parts) {
        Ok(code) => code,
        Err(diag) => {
            // Best-effort: write diagnostic to stderr file. Ignore errors.
            let _ = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&stderr_path)
                .and_then(|mut f| writeln!(f, "[silent-spawn] {}", diag));
            EXIT_LAUNCHER_ERROR
        }
    };
    std::process::exit(exit_code);
}

fn run(
    stdout_path: &PathBuf,
    stderr_path: &PathBuf,
    child_parts: &[OsString],
) -> Result<i32, String> {
    if child_parts.is_empty() {
        return Err("missing child bin: 0".to_string());
    }

    // Inheritable security attributes for the stdio handles.
    let mut sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: true.into(),
    };

    let stdout_handle = open_for_write(stdout_path, &mut sa)
        .map_err(|code| format!("CreateFileW(stdout) failed: {}", code))?;
    let stderr_handle = open_for_write(stderr_path, &mut sa)
        .map_err(|code| format!("CreateFileW(stderr) failed: {}", code))?;
    let stdin_handle = open_nul(&mut sa)
        .map_err(|code| format!("CreateFileW(NUL) failed: {}", code))?;

    // Build the child command line per MS quoting rules.
    let mut cmdline_w: Vec<u16> = build_cmdline(child_parts);

    // STARTUPINFOW with USESTDHANDLES.
    let mut si: STARTUPINFOW = unsafe { zeroed() };
    si.cb = size_of::<STARTUPINFOW>() as u32;
    si.dwFlags = STARTF_USESTDHANDLES;
    si.hStdInput = stdin_handle;
    si.hStdOutput = stdout_handle;
    si.hStdError = stderr_handle;

    let mut pi: PROCESS_INFORMATION = unsafe { zeroed() };

    let create_result = unsafe {
        CreateProcessW(
            None,
            PWSTR(cmdline_w.as_mut_ptr()),
            None,
            None,
            true,
            PROCESS_CREATION_FLAGS(CREATE_NO_WINDOW),
            None,
            None,
            &si,
            &mut pi,
        )
    };

    // Close our local copies of the stdio handles. The child has its own
    // inherited copies; closing ours lets the OS flush correctly when the
    // child exits.
    unsafe {
        let _ = CloseHandle(stdout_handle);
        let _ = CloseHandle(stderr_handle);
        let _ = CloseHandle(stdin_handle);
    }

    if let Err(_) = create_result {
        let last = unsafe { GetLastError().0 };
        return Err(format!("CreateProcessW failed: {}", last));
    }

    // Wait for the child to exit, then collect its exit code.
    let wait_result = unsafe { WaitForSingleObject(pi.hProcess, INFINITE) };
    if wait_result.0 != 0 {
        // WAIT_OBJECT_0 == 0; anything else is an error or unexpected state.
        let last = unsafe { GetLastError().0 };
        unsafe {
            let _ = CloseHandle(pi.hProcess);
            let _ = CloseHandle(pi.hThread);
        }
        return Err(format!("WaitForSingleObject failed: {}", last));
    }

    let mut exit_code: u32 = 0;
    let exit_result = unsafe { GetExitCodeProcess(pi.hProcess, &mut exit_code) };
    unsafe {
        let _ = CloseHandle(pi.hProcess);
        let _ = CloseHandle(pi.hThread);
    }
    if let Err(_) = exit_result {
        let last = unsafe { GetLastError().0 };
        return Err(format!("GetExitCodeProcess failed: {}", last));
    }

    // Forward child exit code, clamped into 0..=999 so it doesn't collide
    // with the launcher's reserved 1000+ range.
    let clamped = (exit_code as i32).clamp(0, 999);
    Ok(clamped)
}

fn open_for_write(path: &PathBuf, sa: &mut SECURITY_ATTRIBUTES) -> Result<HANDLE, u32> {
    let wide = to_wide_nul(path.as_os_str());
    let handle = unsafe {
        CreateFileW(
            PWSTR(wide.as_ptr() as *mut u16),
            FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            Some(sa as *mut SECURITY_ATTRIBUTES),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };
    match handle {
        Ok(h) if h != INVALID_HANDLE_VALUE => Ok(h),
        Ok(_) => Err(unsafe { GetLastError().0 }),
        Err(_) => Err(unsafe { GetLastError().0 }),
    }
}

fn open_nul(sa: &mut SECURITY_ATTRIBUTES) -> Result<HANDLE, u32> {
    let nul: Vec<u16> = "NUL\0".encode_utf16().collect();
    let handle = unsafe {
        CreateFileW(
            PWSTR(nul.as_ptr() as *mut u16),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            Some(sa as *mut SECURITY_ATTRIBUTES),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };
    match handle {
        Ok(h) if h != INVALID_HANDLE_VALUE => Ok(h),
        Ok(_) => Err(unsafe { GetLastError().0 }),
        Err(_) => Err(unsafe { GetLastError().0 }),
    }
}

fn to_wide_nul(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(once(0)).collect()
}

// MS-documented command-line argument quoting. Reference:
// "Parsing C++ Command-Line Arguments" (MSDN) / Raymond Chen's "Everyone
// quotes command line arguments the wrong way". Produces a single UTF-16
// null-terminated buffer suitable for CreateProcessW's lpCommandLine.
fn build_cmdline(parts: &[OsString]) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.push(b' ' as u16);
        }
        append_quoted(&mut out, p);
    }
    out.push(0); // null-terminator for lpCommandLine
    out
}

fn append_quoted(out: &mut Vec<u16>, arg: &OsString) {
    let wide: Vec<u16> = arg.encode_wide().collect();
    let needs_quotes = wide.is_empty()
        || wide.iter().any(|&c| c == b' ' as u16 || c == b'\t' as u16 || c == b'"' as u16 || c == b'\n' as u16 || c == 0x0b /*VT*/);

    if !needs_quotes {
        out.extend_from_slice(&wide);
        return;
    }

    out.push(b'"' as u16);
    let mut i = 0;
    while i < wide.len() {
        let mut backslashes = 0;
        while i < wide.len() && wide[i] == b'\\' as u16 {
            backslashes += 1;
            i += 1;
        }
        if i == wide.len() {
            // End of string: double the trailing backslashes so they aren't
            // interpreted as escaping the closing quote.
            for _ in 0..(backslashes * 2) {
                out.push(b'\\' as u16);
            }
        } else if wide[i] == b'"' as u16 {
            // Backslashes preceding a quote: double them, then escape the
            // quote with a backslash.
            for _ in 0..(backslashes * 2 + 1) {
                out.push(b'\\' as u16);
            }
            out.push(b'"' as u16);
            i += 1;
        } else {
            // Backslashes not followed by a quote: pass through verbatim.
            for _ in 0..backslashes {
                out.push(b'\\' as u16);
            }
            out.push(wide[i]);
            i += 1;
        }
    }
    out.push(b'"' as u16);
}
