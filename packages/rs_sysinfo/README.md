# rs_sysinfo

Processes and facts about the system, with the API of the Rust crate `sysinfo`, for
programs made by `shibac import`. Linux and macOS.

```shiba
use rs_sysinfo::ProcessesToUpdate
use rs_sysinfo::System

fn main() {
    let mut system = System::new()
    system.refresh_processes(ProcessesToUpdate::All, true)
    for (pid, process) in system.processes() {
        println("{pid} {}", process.name().to_string_lossy())
    }
}
```

- `System`: `new`, `new_all`, `refresh_processes`, `refresh_processes_specifics`,
  `processes`, `process`, and for the system itself `name`, `os_version`,
  `kernel_version`, `boot_time` and `uptime`.
- `Process`: `pid`, `name`, `parent`, `status`, `start_time`, `run_time`,
  `cpu_usage`, `memory`, `virtual_memory`, `user_id`, `exe`, `cmd`, `cwd`,
  `environ` and `kill`.
- `ProcessRefreshKind` says what to read. The name, the parent, the status and the
  start time are always read.

Differences from Rust:

- On Linux, threads are not listed as processes.
- `name` is an `OsStr` and `exe` and `cwd` are `Path`s, by value.
- On macOS:
  - `status` is `Run` for nearly every live process, sleeping ones too.
  - The processes include 0, `kernel_task`.
  - Of another user's process, memory and CPU time are 0, `cwd` is `None`, and
    `cmd` and `environ` are empty.
  - The name is the program's file name, or the kernel's 16 bytes of it when the
    path cannot be read.

Left out: Windows, memory and processor totals, disks, networks, components, users and
groups.
