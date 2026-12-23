//! A test binary started once as `binary --shiba-fork-server`
//! (`runtime/shiba_rt/entry.c`), which forks a child per test instead of
//! `shibac test` spawning the binary per test (~6 ms CPU against ~0.65).
//!
//! The socket is the server's fd 0. A request is the test's index with the
//! write ends of its stdout and stderr pipes (`SCM_RIGHTS`); the reply is the
//! child's raw wait status and a newline. The server sends one newline when it
//! is ready.

use std::io::{self, PipeReader, Read};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use crate::context::ChildEnv;

/// One running server: one test at a time.
pub struct Server {
    process: Child,
    socket: Option<UnixStream>,
    ready: bool,
}

/// How long a server may take to start: a scanner can hold a new binary's
/// first exec for seconds.
const START_LIMIT: Duration = Duration::from_mins(1);

impl Server {
    /// `binary` as a server, in the environment its tests would get.
    pub fn start(binary: &Path, child: Option<&ChildEnv>) -> Option<Server> {
        let (ours, theirs) = UnixStream::pair().ok()?;
        let mut command = Command::new(binary);
        command.arg("--shiba-fork-server");
        if let Some(child) = child {
            child.apply(&mut command);
        }
        command
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let process = command.spawn().ok()?;
        Some(Server {
            process,
            socket: Some(ours),
            ready: false,
        })
    }

    /// Run test `index` in a forked child: what `binary <index>`'s
    /// `Command::output` would give. An error is the protocol's (a binary
    /// that predates it, a dead server): spawn the test instead.
    /// Past `limit`, the test's process group is killed (closing the
    /// socket makes the server do it) and the flag is set; the server is gone.
    pub fn output(&mut self, index: usize, limit: Option<Duration>) -> io::Result<(Output, bool)> {
        let socket = self.socket.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        if !self.ready {
            let mut byte = [0u8];
            if !readable(socket, Some(Instant::now() + START_LIMIT)) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if socket.read(&mut byte)? != 1 || byte[0] != b'\n' {
                return Err(io::ErrorKind::InvalidData.into());
            }
            self.ready = true;
        }
        let (out, out_w) = io::pipe()?;
        let (err, err_w) = io::pipe()?;
        send(
            socket,
            index.to_string().as_bytes(),
            [out_w.as_raw_fd(), err_w.as_raw_fd()],
        )?;
        drop((out_w, err_w));
        let mut pipes = [Some(out), Some(err)];
        let mut read = [Vec::new(), Vec::new()];
        let deadline = limit.map(|l| Instant::now() + l);
        let mut timed_out = drain(&mut pipes, &mut read, deadline)?;
        let mut reply = Vec::new();
        // The test may close its pipes and hang: the deadline covers the reply.
        let socket = self.socket.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        while !timed_out && reply.last() != Some(&b'\n') {
            if !readable(socket, deadline) {
                timed_out = true;
                break;
            }
            let mut byte = [0u8];
            if socket.read(&mut byte)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            reply.push(byte[0]);
        }
        if timed_out {
            drop(self.socket.take());
            // A holdout that left the group keeps its pipe: stop waiting.
            let _ = drain(&mut pipes, &mut read, Some(Instant::now() + KILL_GRACE));
            let _ = self.process.wait();
            let [stdout, stderr] = read;
            let output = Output {
                status: ExitStatus::from_raw(libc::SIGKILL),
                stdout,
                stderr,
            };
            return Ok((output, true));
        }
        let [stdout, stderr] = read;
        let status: i32 = std::str::from_utf8(&reply)
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .ok_or(io::ErrorKind::InvalidData)?;
        let output = Output {
            status: ExitStatus::from_raw(status),
            stdout,
            stderr,
        };
        Ok((output, false))
    }
}

impl Drop for Server {
    /// EOF ends the server between tests.
    fn drop(&mut self) {
        drop(self.socket.take());
        let _ = self.process.wait();
    }
}

/// Send `text` with `fds` attached.
fn send(socket: &UnixStream, text: &[u8], fds: [RawFd; 2]) -> io::Result<()> {
    let size = std::mem::size_of_val(&fds) as u32;
    // SAFETY: CMSG_SPACE/CMSG_LEN compute sizes only.
    let (space, len) = unsafe { (libc::CMSG_SPACE(size) as usize, libc::CMSG_LEN(size)) };
    let mut control = [0u64; 8];
    assert!(space <= std::mem::size_of_val(&control));
    let mut iov = libc::iovec {
        iov_base: text.as_ptr().cast_mut().cast(),
        iov_len: text.len(),
    };
    // SAFETY: a zeroed msghdr is valid; the header written lies inside
    // `control`, which outlives the call, and `iov` points at `text`.
    let sent = unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &raw mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        let header = libc::CMSG_FIRSTHDR(&raw const msg);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = len as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(header).cast(), 2);
        loop {
            let sent = libc::sendmsg(socket.as_raw_fd(), &raw const msg, 0);
            if sent >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                break sent;
            }
        }
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    if sent as usize != text.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(())
}

/// Whether `socket` is readable before `deadline`.
fn readable(socket: &UnixStream, deadline: Option<Instant>) -> bool {
    loop {
        let wait = deadline.map_or(-1, millis_left);
        let mut fd = libc::pollfd {
            fd: socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one live pollfd.
        let ready = unsafe { libc::poll(&raw mut fd, 1, wait) };
        if ready > 0
            || (ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted)
        {
            return true;
        }
        if ready == 0 {
            return false;
        }
    }
}

/// Milliseconds to `deadline`, rounded up; 0 once past.
fn millis_left(deadline: Instant) -> i32 {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return 0;
    }
    left.as_millis().saturating_add(1).min(i32::MAX as u128) as i32
}

/// How long the output of a killed test is waited for.
const KILL_GRACE: Duration = Duration::from_secs(2);

/// Read both pipes to EOF at once, as `Command::output` does; true when
/// `deadline` came first.
fn drain(
    pipes: &mut [Option<PipeReader>; 2],
    read: &mut [Vec<u8>; 2],
    deadline: Option<Instant>,
) -> io::Result<bool> {
    let mut chunk = vec![0u8; 64 * 1024];
    while pipes.iter().any(Option::is_some) {
        let mut polled: Vec<(usize, libc::pollfd)> = pipes
            .iter()
            .enumerate()
            .filter_map(|(at, pipe)| {
                let pipe = pipe.as_ref()?;
                Some((
                    at,
                    libc::pollfd {
                        fd: pipe.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ))
            })
            .collect();
        let mut fds: Vec<libc::pollfd> = polled.iter().map(|(_, fd)| *fd).collect();
        let wait = deadline.map_or(-1, millis_left);
        // SAFETY: `fds` is a live array of `fds.len()` pollfds.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, wait) };
        if ready < 0 {
            let why = io::Error::last_os_error();
            if why.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(why);
        }
        if ready == 0 && deadline.is_some() {
            return Ok(true);
        }
        for ((at, _), fd) in polled.iter_mut().zip(&fds) {
            if fd.revents == 0 {
                continue;
            }
            let Some(pipe) = pipes[*at].as_mut() else {
                continue;
            };
            match pipe.read(&mut chunk) {
                Ok(0) => pipes[*at] = None,
                Ok(n) => read[*at].extend_from_slice(&chunk[..n]),
                Err(why) if why.kind() == io::ErrorKind::Interrupted => {}
                Err(why) => return Err(why),
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A binary that ignores the flag (one built by an older compiler) is a protocol
    /// error, not a result.
    #[test]
    fn a_binary_without_the_protocol_is_an_error() {
        let mut server = Server::start(Path::new("/usr/bin/true"), None).expect("start");
        assert!(server.output(0, None).is_err());
        assert!(server.output(1, None).is_err());
    }
}
