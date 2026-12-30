//! A test binary started once as `binary --shiba-fork-server`
//! (`runtime/shiba_rt/entry.c`), which forks a child per test instead of
//! `shibac test` spawning the binary per test (~6 ms CPU against ~0.65).
//!
//! The socket is the server's fd 0. A request is the test's index, and ` new` for a child
//! that runs the binary again instead of going on as a copy of the server, with the
//! write ends of its stdout and stderr pipes (`SCM_RIGHTS`); the reply is the
//! child's raw wait status, or `again` if there could be none, and a newline. The server sends one newline when it
//! is ready.

use std::io::{self, PipeReader, Read};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use crate::context::ChildEnv;
use crate::harness::{Kept, KILL_GRACE};

/// One running server: one test at a time.
pub struct Server {
    process: Child,
    socket: Option<UnixStream>,
    /// Whether it speaks the protocol.
    pub ready: bool,
    /// Whether a test was asked for whose end is not known.
    pub asked: bool,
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
            asked: false,
        })
    }

    /// Run test `index` in a child, with `new` one that ran `exec`: what `binary <index>`'s
    /// `Command::output` would give. An error is the protocol's (a binary
    /// that predates it, a dead server): spawn the test instead, unless it was `asked` for.
    /// Past `limit`, the test's process group is killed (closing the
    /// socket makes the server do it) and the flag is set; the server is gone.
    pub fn output(
        &mut self,
        index: usize,
        new: bool,
        limit: Option<Duration>,
    ) -> io::Result<(Output, bool)> {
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
            format!("{index}{}", if new { " new" } else { "" }).as_bytes(),
            [out_w.as_raw_fd(), err_w.as_raw_fd()],
        )?;
        self.asked = true;
        drop((out_w, err_w));
        let mut pipes = [Some(out), Some(err)];
        let mut kept = [Kept::default(), Kept::default()];
        let mut reply = Vec::new();
        let end = limit.map(|l| Instant::now() + l);
        let done = drain(&mut pipes, &mut kept, Some((socket, &mut reply)), end)?;
        let status = if done {
            self.asked = reply != b"again\n";
            let status: i32 = std::str::from_utf8(&reply)
                .ok()
                .and_then(|text| text.trim().parse().ok())
                .ok_or(io::ErrorKind::InvalidData)?;
            // What the test left running may keep the pipes open. The server ends it
            // at the next test or at EOF.
            drain(
                &mut pipes,
                &mut kept,
                None,
                Some(Instant::now() + KILL_GRACE),
            )?;
            status
        } else {
            drop(self.socket.take());
            // A holdout that left the group keeps its pipe: stop waiting.
            let _ = drain(
                &mut pipes,
                &mut kept,
                None,
                Some(Instant::now() + KILL_GRACE),
            );
            let _ = self.process.wait();
            libc::SIGKILL
        };
        self.asked = false;
        let [mut stdout, mut stderr] = kept;
        let output = Output {
            status: ExitStatus::from_raw(status),
            stdout: stdout.take(),
            stderr: stderr.take(),
        };
        Ok((output, !done))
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

/// Read both pipes at once until the server's `reply` is whole, or else until both end.
/// False when `deadline` came first.
fn drain(
    pipes: &mut [Option<PipeReader>; 2],
    kept: &mut [Kept; 2],
    mut reply: Option<(&mut UnixStream, &mut Vec<u8>)>,
    deadline: Option<Instant>,
) -> io::Result<bool> {
    /// The place of the socket.
    const REPLY: usize = 2;
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let done = match &reply {
            // The test may close its pipes and hang.
            Some((_, text)) => text.last() == Some(&b'\n'),
            None => pipes.iter().all(Option::is_none),
        };
        if done {
            return Ok(true);
        }
        let open = (pipes.iter().enumerate())
            .filter_map(|(at, pipe)| Some((at, pipe.as_ref()?.as_raw_fd())))
            .chain(
                reply
                    .as_ref()
                    .map(|(socket, _)| (REPLY, socket.as_raw_fd())),
            );
        let (places, mut fds): (Vec<usize>, Vec<libc::pollfd>) = open
            .map(|(at, fd)| {
                let events = libc::POLLIN;
                (
                    at,
                    libc::pollfd {
                        fd,
                        events,
                        revents: 0,
                    },
                )
            })
            .unzip();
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
            return Ok(false);
        }
        for (at, _) in places.iter().zip(&fds).filter(|(_, fd)| fd.revents != 0) {
            let got = match (pipes.get_mut(*at), &mut reply) {
                (Some(Some(pipe)), _) => pipe.read(&mut chunk),
                (None, Some((socket, _))) => socket.read(&mut chunk),
                _ => continue,
            };
            match (got, &mut reply) {
                (Err(why), _) if why.kind() == io::ErrorKind::Interrupted => {}
                (Err(why), _) => return Err(why),
                (Ok(0), Some(_)) if *at == REPLY => return Err(io::ErrorKind::UnexpectedEof.into()),
                (Ok(0), _) => pipes[*at] = None,
                (Ok(n), Some((_, text))) if *at == REPLY => text.extend_from_slice(&chunk[..n]),
                (Ok(n), _) => kept[*at].push(&chunk[..n]),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test that the server could not fork for did not run: it may be started again.
    #[test]
    fn a_failed_fork_is_not_a_run() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = dir.path().join("fake");
        let script = "#!/bin/sh\necho >&0\ndd bs=32 count=1 >/dev/null 2>&1\necho again >&0\n";
        std::fs::write(&fake, script).expect("write");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut server = Server::start(&fake, None).expect("start");
        assert!(server.output(0, false, None).is_err());
        assert!(server.ready && !server.asked);
    }

    /// A binary that ignores the flag (one built by an older compiler) is a protocol
    /// error, not a result.
    #[test]
    fn a_binary_without_the_protocol_is_an_error() {
        let mut server = Server::start(Path::new("/usr/bin/true"), None).expect("start");
        assert!(server.output(0, false, None).is_err());
        assert!(server.output(1, true, None).is_err());
    }
}
