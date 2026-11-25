use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::Path,
};
use tokio::io::{unix::AsyncFd, Interest};

pub struct Serial(AsyncFd<File>);

impl Serial {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(path)?;
        let fd = file.as_raw_fd();
        let mut settings = std::mem::MaybeUninit::uninit();
        // The owned file keeps fd valid. tcgetattr initializes settings on success.
        unsafe {
            check(libc::tcgetattr(fd, settings.as_mut_ptr()))?;
            let mut settings = settings.assume_init();
            libc::cfmakeraw(&mut settings);
            settings.c_iflag &= !(libc::IXOFF | libc::IXANY);
            settings.c_cflag =
                (settings.c_cflag | libc::CLOCAL | libc::CREAD) & !(libc::CRTSCTS | libc::CSTOPB);
            check(libc::cfsetispeed(&mut settings, libc::B115200))?;
            check(libc::cfsetospeed(&mut settings, libc::B115200))?;
            check(libc::tcsetattr(fd, libc::TCSAFLUSH, &settings))?;
        }
        Ok(Self(AsyncFd::new(file)?))
    }

    pub async fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0
            .async_io(Interest::READABLE, |mut file| file.read(buffer))
            .await
    }

    pub async fn write_all(&self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let count = self
                .0
                .async_io(Interest::WRITABLE, |mut file| file.write(bytes))
                .await?;
            if count == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            bytes = &bytes[count..];
        }
        Ok(())
    }
}

fn check(result: libc::c_int) -> io::Result<()> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
