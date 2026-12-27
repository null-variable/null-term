//! Finds the program that has a terminal on Windows, which has no process groups to ask for it.

use std::{
    ffi::c_void,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null_mut,
    sync::Mutex,
    time::{Duration, Instant},
};
use windows_sys::{
    Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation},
    Win32::{
        Foundation::{FILETIME, INVALID_HANDLE_VALUE, LocalFree, UNICODE_STRING},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
        UI::Shell::CommandLineToArgvW,
    },
};

/// Several questions about several panes come at once, and each list takes a while to make.
const KEPT: Duration = Duration::from_millis(50);
/// Only these hand the terminal to what they start. The children of others are their own matter,
/// like the commands of an agent.
const SHELLS: [&str; 4] = ["bash", "cmd", "powershell", "pwsh"];

#[derive(Clone)]
struct Process {
    id: u32,
    parent: u32,
    /// In lowercase and without `.exe`.
    name: String,
}

static LIST: Mutex<Option<(Instant, Vec<Process>)>> = Mutex::new(None);

fn with_list<T>(read: impl FnOnce(&[Process]) -> T) -> T {
    let mut kept = LIST.lock().unwrap();
    let (_, list) = match kept.take() {
        Some((at, list)) if at.elapsed() < KEPT => kept.insert((at, list)),
        _ => kept.insert((Instant::now(), list())),
    };
    read(list)
}

fn list() -> Vec<Process> {
    let mut list = Vec::new();
    // SAFETY: takes no pointers.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return list;
    }
    // SAFETY: the handle is valid, and nothing else closes it.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: the entry has the size that it tells.
    let mut goes_on = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    while goes_on != 0 {
        let name = entry.szExeFile.split(|unit| *unit == 0).next();
        let name = String::from_utf16_lossy(name.unwrap_or_default()).to_lowercase();
        list.push(Process {
            id: entry.th32ProcessID,
            parent: entry.th32ParentProcessID,
            name: name.strip_suffix(".exe").unwrap_or(&name).to_owned(),
        });
        // SAFETY: as above.
        goes_on = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    list
}

// shortcut: programs with a window count too, although shells do not wait for them. Upgrade by
// reading the subsystem of the program if the question before closing such a pane turns out to
// bother.
/// Follows the shells from the process `first` to the latest program that they started.
pub fn foreground(first: u32) -> Option<u32> {
    with_list(|list| {
        let mut current = list.iter().find(|process| process.id == first)?;
        // An id that is used again could lead around in a circle.
        for _ in 0..list.len() {
            if !SHELLS.contains(&&*current.name) {
                break;
            }
            let Some(start) = started(current.id) else {
                break;
            };
            let children = list.iter().filter(|process| {
                process.parent == current.id
                    && process.id != current.id
                    && process.name != "conhost"
            });
            let latest = children
                .filter_map(|child| Some((started(child.id)?, child)))
                // Older ones belong to an earlier process with the same id.
                .filter(|(at, _)| *at >= start)
                .max_by_key(|(at, _)| *at);
            let Some((_, child)) = latest else { break };
            current = child;
        }
        Some(current.id)
    })
}

pub fn name(id: u32) -> Option<String> {
    with_list(|list| {
        let process = list.iter().find(|process| process.id == id)?;
        Some(process.name.clone())
    })
}

fn open(id: u32) -> Option<OwnedHandle> {
    // SAFETY: takes no pointers.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id) };
    // SAFETY: the handle is valid, and nothing else closes it.
    (!process.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(process) })
}

/// When the process started, or `None` if it has ended or belongs to someone else.
fn started(id: u32) -> Option<u64> {
    let process = open(id)?;
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the handle is valid, and so are the pointers during the call.
    let is_read = unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &mut start,
            &mut end,
            &mut kernel,
            &mut user,
        )
    };
    (is_read != 0).then(|| u64::from(start.dwHighDateTime) << 32 | u64::from(start.dwLowDateTime))
}

pub fn args(id: u32) -> Option<Vec<String>> {
    let process = open(id)?;
    let read = |buffer: *mut c_void, size: u32, needed: &mut u32| {
        // SAFETY: the callers pass a buffer as large as the size says, or none to learn the size.
        unsafe {
            NtQueryInformationProcess(
                process.as_raw_handle(),
                ProcessCommandLineInformation,
                buffer,
                size,
                needed,
            )
        }
    };
    let mut size = 0;
    read(null_mut(), 0, &mut size);
    // Aligned for the `UNICODE_STRING` at the start. The text follows it.
    let mut buffer = vec![0_u64; (size as usize).div_ceil(8)];
    if size < size_of::<UNICODE_STRING>() as u32
        || read(buffer.as_mut_ptr().cast(), size, &mut 0) < 0
    {
        return None;
    }
    // SAFETY: the call succeeded, so the buffer starts with a string that points into it.
    let line = unsafe {
        let line = &*buffer.as_ptr().cast::<UNICODE_STRING>();
        if line.Buffer.is_null() {
            return None;
        }
        std::slice::from_raw_parts(line.Buffer, usize::from(line.Length) / 2)
    };
    split(line)
}

/// Splits a command line as most programs do themselves.
fn split(line: &[u16]) -> Option<Vec<String>> {
    // Without a command line, Windows would tell about this program.
    if line.is_empty() {
        return None;
    }
    let line: Vec<u16> = line.iter().copied().chain([0]).collect();
    let mut count = 0;
    // SAFETY: the line ends with a zero.
    let args = unsafe { CommandLineToArgvW(line.as_ptr(), &mut count) };
    if args.is_null() {
        return None;
    }
    let read = |index| {
        // SAFETY: there are `count` pointers to strings that end with a zero.
        unsafe {
            let arg: *const u16 = *args.add(index);
            let len = (0..).take_while(|at| *arg.add(*at) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(arg, len))
        }
    };
    let list = (0..usize::try_from(count).unwrap_or(0)).map(read).collect();
    // SAFETY: the strings were copied, and this is how the list is freed.
    unsafe { LocalFree(args.cast()) };
    Some(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Program, foreground_args, foreground_name, spawn};
    use mux_protocol::GridSize;
    use std::io::{Read, Write};

    #[test]
    fn the_program_that_a_shell_runs_has_the_terminal() {
        let mut pty = spawn(
            Program::Command(vec!["cmd.exe".into()]),
            None,
            &[],
            GridSize {
                cols: 80,
                rows: 24,
                cell_px: (8, 16),
            },
        )
        .unwrap();
        let mut reader = pty.reader;
        std::thread::spawn(move || {
            let mut buffer = [0; 1024];
            while reader.read(&mut buffer).is_ok_and(|read| read > 0) {}
        });
        let shell = pty.child.process_id();
        let wait_for = |name: &str| {
            let end = Instant::now() + Duration::from_secs(30);
            loop {
                let found = foreground_name(&*pty.master, shell);
                if found.as_deref() == Some(name) {
                    return;
                }
                assert!(Instant::now() < end, "{found:?} instead of {name}");
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        // The console asks where the cursor is before it goes on.
        pty.writer.write_all(b"\x1b[1;1R").unwrap();
        wait_for("cmd");
        assert_eq!(crate::foreground(&*pty.master, shell), shell);
        pty.writer.write_all(b"ping -n 60 127.0.0.1\r").unwrap();
        wait_for("ping");
        let args = foreground_args(&*pty.master, shell).unwrap();
        assert_eq!(args[1..], ["-n", "60", "127.0.0.1"]);
        assert_ne!(crate::foreground(&*pty.master, shell), shell);
        pty.writer.write_all(b"\x03").unwrap();
        wait_for("cmd");
        pty.child.kill().unwrap();
    }

    #[test]
    fn command_lines_are_split() {
        let split = |line: &str| split(&line.encode_utf16().collect::<Vec<_>>());
        let args = split(r#""C:\Program Files\node.exe" cli.js "a b" 한글"#).unwrap();
        assert_eq!(
            args,
            [r"C:\Program Files\node.exe", "cli.js", "a b", "한글"]
        );
        assert_eq!(split(""), None);
    }

    /// Typing asks for it too, so it must not take long.
    #[test]
    fn a_list_is_made_quickly() {
        let start = Instant::now();
        for _ in 0..20 {
            assert!(
                list()
                    .iter()
                    .any(|process| process.id == std::process::id())
            );
        }
        let each = start.elapsed() / 20;
        println!("a list of processes takes {each:?}");
        assert!(each < Duration::from_millis(50), "{each:?}");
    }
}
