//! An async file that stays deterministic inside a simulation.
//!
//! [`tokio::fs::File`] does its IO on tokio's blocking pool, so when its operations finish
//! depends on other threads, which a deterministic simulation cannot allow (see [`crate::sim`]).
//! Inside a simulation [`File`] does plain synchronous IO instead. Everywhere else it is a
//! [`tokio::fs::File`].

use std::{
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
    pin::Pin,
    task::{Context, Poll},
};

use tokio::io::{AsyncRead, AsyncSeek, AsyncWrite, ReadBuf};

#[derive(Debug)]
pub enum File {
    Tokio(tokio::fs::File),
    Sim {
        file: std::fs::File,
        /// The result of the last `start_seek`, until `poll_complete` collects it.
        seek: Option<io::Result<u64>>,
    },
}

impl File {
    pub fn from_std(file: std::fs::File) -> Self {
        if crate::sim::is_active() {
            Self::Sim { file, seek: None }
        } else {
            Self::Tokio(tokio::fs::File::from_std(file))
        }
    }

    pub async fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        if crate::sim::is_active() {
            Ok(Self::from_std(std::fs::File::open(path)?))
        } else {
            Ok(Self::Tokio(tokio::fs::File::open(path).await?))
        }
    }

    /// A new handle to the same file, for blocking code, once pending operations finished.
    pub async fn try_clone_std(&self) -> io::Result<std::fs::File> {
        match self {
            Self::Tokio(file) => Ok(file.try_clone().await?.into_std().await),
            Self::Sim { file, .. } => file.try_clone(),
        }
    }
}

impl AsyncRead for File {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tokio(file) => Pin::new(file).poll_read(cx, buf),
            Self::Sim { file, .. } => {
                let read = file.read(buf.initialize_unfilled())?;
                buf.advance(read);
                Poll::Ready(Ok(()))
            }
        }
    }
}

impl AsyncWrite for File {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tokio(file) => Pin::new(file).poll_write(cx, buf),
            Self::Sim { file, .. } => Poll::Ready(file.write(buf)),
        }
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tokio(file) => Pin::new(file).poll_write_vectored(cx, bufs),
            Self::Sim { file, .. } => Poll::Ready(file.write_vectored(bufs)),
        }
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            Self::Tokio(file) => file.is_write_vectored(),
            Self::Sim { .. } => true,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tokio(file) => Pin::new(file).poll_flush(cx),
            Self::Sim { file, .. } => Poll::Ready(file.flush()),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tokio(file) => Pin::new(file).poll_shutdown(cx),
            Self::Sim { file, .. } => Poll::Ready(file.flush()),
        }
    }
}

impl AsyncSeek for File {
    fn start_seek(self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        match self.get_mut() {
            Self::Tokio(file) => Pin::new(file).start_seek(position),
            Self::Sim { file, seek } => {
                *seek = Some(file.seek(position));
                Ok(())
            }
        }
    }

    fn poll_complete(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        match self.get_mut() {
            Self::Tokio(file) => Pin::new(file).poll_complete(cx),
            Self::Sim { file, seek } => {
                Poll::Ready(seek.take().unwrap_or_else(|| file.stream_position()))
            }
        }
    }
}
