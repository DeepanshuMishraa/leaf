//! The terminal surface of a Rex block. The private tty gives all Leaf providers the same
//! keyboard, window size and pixel geometry without opening a Rex terminal or running a shell.

use std::fs::File;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::thread;

use serde_json::Value;

const INPUT: u8 = 1;
const RESIZE: u8 = 2;
const MAX_FRAME: usize = 16 << 20;

pub(super) fn command(
    block: &str,
    session: &str,
    args: &[String],
    cwd: &Path,
    dir: &Path,
) -> io::Result<Command> {
    let mut cmd = Command::new(crate::executable()?);
    cmd.args(args)
        .current_dir(cwd)
        .env_remove("REX_PLUGIN_PIPES")
        .env("REX_BLOCK", block)
        .env("REX_SESSION", session)
        .env(super::WORKER, dir);
    Ok(cmd)
}

#[derive(Clone, Copy)]
pub(super) struct Size([u32; 4]);

impl Size {
    pub(super) fn read(value: &Value) -> io::Result<Self> {
        let mut size = [0; 4];
        for (n, name) in ["columns", "rows", "cell_width", "cell_height"]
            .iter()
            .enumerate()
        {
            size[n] = value[name]
                .as_u64()
                .unwrap_or(0)
                .try_into()
                .map_err(io::Error::other)?;
        }
        Ok(Self(size))
    }

    pub(super) fn send(self, mut out: impl Write) -> io::Result<()> {
        out.write_all(&[RESIZE, 0, 0, 0, 16])?;
        for n in self.0 {
            out.write_all(&n.to_be_bytes())?;
        }
        Ok(())
    }

    fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() != 16 {
            return Err(io::Error::other("invalid Rex resize frame"));
        }
        let mut size = [0; 4];
        for (n, word) in size.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *n = u32::from_be_bytes(*word);
        }
        Ok(Self(size))
    }

    fn window(self) -> io::Result<libc::winsize> {
        let [cols, rows, width, height] = self.0;
        if !(1..=65535).contains(&cols) || !(1..=65535).contains(&rows) {
            return Err(io::Error::other("invalid Rex view size"));
        }
        Ok(libc::winsize {
            ws_col: cols as u16,
            ws_row: rows as u16,
            ws_xpixel: cols.saturating_mul(width).min(65535) as u16,
            ws_ypixel: rows.saturating_mul(height).min(65535) as u16,
        })
    }
}

fn frame(mut input: impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0; 5];
    input.read_exact(&mut head)?;
    let length = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if length > MAX_FRAME {
        return Err(io::Error::other("oversized Rex input frame"));
    }
    let mut data = vec![0; length];
    input.read_exact(&mut data)?;
    Ok((head[0], data))
}

pub(super) fn initial(input: &mut UnixStream) -> io::Result<Size> {
    let (kind, data) = frame(input)?;
    if kind != RESIZE {
        return Err(io::Error::other("missing Rex view size"));
    }
    Size::decode(&data)
}

fn events(mut input: &UnixStream, mut tty: File) -> io::Result<()> {
    loop {
        let (kind, data) = frame(&mut input)?;
        match kind {
            INPUT => tty.write_all(&data)?,
            RESIZE => {
                let window = Size::decode(&data)?.window()?;
                if unsafe { libc::ioctl(tty.as_raw_fd(), libc::TIOCSWINSZ, &window) } < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            _ => {}
        }
    }
}

fn pair(size: Size) -> io::Result<(File, File)> {
    let (mut master, mut slave) = (-1, -1);
    let mut window = size.window()?;
    if unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut window,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    let pair = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
    for fd in [master, slave] {
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(pair)
}

pub(super) fn run(
    mut cmd: Command,
    stream: UnixStream,
    size: Size,
) -> io::Result<Option<ExitCode>> {
    let (mut master, slave) =
        pair(size).map_err(|e| io::Error::other(format!("opening tty: {e}")))?;
    let input = master.try_clone()?;
    let reader = stream.try_clone()?;
    let mut output = stream.try_clone()?;
    cmd.stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave);
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| io::Error::other(format!("starting Leaf: {e}")))?;
    drop(cmd);
    let (done, end) = std::sync::mpsc::channel();
    let disconnected = done.clone();
    thread::spawn(move || {
        let _ = events(&reader, input);
        let _ = disconnected.send(true);
    });
    thread::spawn(move || {
        let _ = io::copy(&mut master, &mut output);
        let _ = done.send(false);
    });
    let disconnected = end.recv().unwrap_or(true);
    let _ = stream.shutdown(Shutdown::Both);
    if disconnected {
        unsafe { libc::kill(-(child.id() as i32), libc::SIGHUP) };
    }
    let status = child.wait()?;
    Ok((!disconnected).then(|| ExitCode::from(status.code().unwrap_or(1) as u8)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_round_trip_in_network_order_and_set_pixel_geometry() {
        let mut wire = Vec::new();
        Size([132, 37, 9, 18]).send(&mut wire).unwrap();
        let (kind, bytes) = frame(wire.as_slice()).unwrap();
        assert_eq!(kind, RESIZE);
        assert_eq!(&bytes[..4], &[0, 0, 0, 132]);
        let size = Size::decode(&bytes).unwrap().window().unwrap();
        assert_eq!((size.ws_col, size.ws_row), (132, 37));
        assert_eq!((size.ws_xpixel, size.ws_ypixel), (1188, 666));
    }

    #[test]
    fn invalid_frames_fail_before_writing_to_the_tty() {
        assert!(frame(&[INPUT, 255, 255, 255, 255][..]).is_err());
        assert!(frame(&[INPUT, 0, 0, 0, 2, 1][..]).is_err());
        assert!(Size::decode(&[0; 15]).is_err());
        assert!(Size([0, 24, 0, 0]).window().is_err());
        assert!(Size([80, 65536, 0, 0]).window().is_err());
    }
}
