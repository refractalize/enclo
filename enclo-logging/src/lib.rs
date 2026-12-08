//! Host diagnostics. Command output and credential protocols never pass through here.
use anyhow::{bail, Context, Result};
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    net::Shutdown,
    os::unix::{fs::OpenOptionsExt, io::OwnedFd, net::UnixStream},
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};
use tracing::{Level, Metadata};
use tracing_subscriber::{fmt::MakeWriter, EnvFilter};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Journal,
    File,
}
impl Target {
    pub fn from_env() -> Result<Self> {
        let value = std::env::var("ENCLO_LOG_TARGET");
        match value {
            Ok(value) => Self::parse(Some(&value)),
            Err(std::env::VarError::NotPresent) => Self::parse(None),
            Err(error) => Err(error).context("invalid ENCLO_LOG_TARGET"),
        }
    }
    fn parse(value: Option<&str>) -> Result<Self> {
        match value {
            Some("journal") => Ok(Self::Journal),
            Some("file") => Ok(Self::File),
            None if cfg!(target_os = "linux") => Ok(Self::Journal),
            None => Ok(Self::File),
            Some(_) => bail!("ENCLO_LOG_TARGET must be journal or file"),
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Journal => "journal",
            Self::File => "file",
        }
    }
    /// Open a diagnostic stream for a background child; never use for protocol stdout.
    pub fn open(self, path: &Path) -> Result<File> {
        match self {
            Self::Journal => journal_stream(Path::new("/run/systemd/journal/stdout"), false),
            Self::File => OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(path)
                .with_context(|| format!("open log {}", path.display())),
        }
    }
    pub fn location(self, path: &Path) -> String {
        match self {
            Self::Journal => {
                "journalctl -t enclo (filter by your UID when sharing a machine)".into()
            }
            Self::File => path.display().to_string(),
        }
    }
}

// Journald's stream protocol, as used by sd_journal_stream_fd: identifier,
// empty unit (journald supplies trusted attribution), priority, level prefixes,
// then three forwarding flags. No libsystemd dependency is needed.
fn journal_stream(path: &Path, level_prefix: bool) -> Result<File> {
    let mut stream = UnixStream::connect(path)
        .context("journal logging unavailable; set ENCLO_LOG_TARGET=file to use file logging")?;
    stream.shutdown(Shutdown::Read)?;
    write!(stream, "enclo\n\n6\n{}\n0\n0\n0\n", u8::from(level_prefix))?;
    Ok(File::from(OwnedFd::from(stream)))
}

#[derive(Clone)]
struct JournalWriter {
    stream: Arc<Mutex<File>>,
    component: &'static str,
}
struct Record<'a> {
    stream: MutexGuard<'a, File>,
    prefix: Option<String>,
}
impl Write for Record<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(prefix) = self.prefix.take() {
            self.stream.write_all(prefix.as_bytes())?;
        }
        self.stream.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
impl<'a> MakeWriter<'a> for JournalWriter {
    type Writer = Record<'a>;
    fn make_writer(&'a self) -> Self::Writer {
        self.record(6)
    }
    fn make_writer_for(&'a self, meta: &Metadata<'_>) -> Self::Writer {
        let priority = match *meta.level() {
            Level::ERROR => 3,
            Level::WARN => 4,
            Level::INFO => 6,
            _ => 7,
        };
        self.record(priority)
    }
}
impl JournalWriter {
    fn record(&self, priority: u8) -> Record<'_> {
        Record {
            stream: self.stream.lock().unwrap_or_else(|e| e.into_inner()),
            prefix: Some(format!("<{priority}>component={} ", self.component)),
        }
    }
}

/// File mode retains foreground stderr; detached launchers capture it in private logs.
/// Parsing CLI help should happen first so help never depends on journal availability.
pub fn init(component: &'static str, default_filter: &str) -> Result<()> {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter));
    let format = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false);
    match Target::from_env()? {
        Target::Journal => {
            let stream = journal_stream(Path::new("/run/systemd/journal/stdout"), true)?;
            format
                .with_writer(JournalWriter {
                    stream: Arc::new(Mutex::new(stream)),
                    component,
                })
                .try_init()
                .map_err(|e| anyhow::anyhow!("initialize logging: {e}"))?;
        }
        Target::File => format
            .with_writer(io::stderr)
            .try_init()
            .map_err(|e| anyhow::anyhow!("initialize logging: {e}"))?,
    }
    tracing::debug!(component, "logging initialized");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Read, os::unix::net::UnixListener};

    #[test]
    fn target_defaults_and_validation() {
        assert_eq!(
            Target::parse(None).unwrap(),
            if cfg!(target_os = "linux") {
                Target::Journal
            } else {
                Target::File
            }
        );
        assert_eq!(Target::parse(Some("file")).unwrap(), Target::File);
        assert_eq!(Target::parse(Some("journal")).unwrap(), Target::Journal);
        assert!(Target::parse(Some("")).is_err());
        assert!(Target::parse(Some("journla")).is_err());
    }

    #[test]
    fn journal_stream_keeps_priority_and_does_not_claim_a_unit() {
        let path = std::env::temp_dir().join(format!("enclo-journal-test-{}", std::process::id()));
        let listener = UnixListener::bind(&path).unwrap();
        let stream = journal_stream(&path, true).unwrap();
        let writer = JournalWriter {
            stream: Arc::new(Mutex::new(stream)),
            component: "test",
        };
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(writer)
            .finish();
        tracing::subscriber::with_default(subscriber, || tracing::warn!("test diagnostic"));
        let (mut peer, _) = listener.accept().unwrap();
        // The writer is already closed; macOS rejects socket options on such a
        // connection with EINVAL, and reading then cannot block anyway.
        let _ = peer.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        let mut text = String::new();
        peer.read_to_string(&mut text).unwrap();
        assert!(text.starts_with("enclo\n\n6\n1\n0\n0\n0\n<4>component=test "));
        assert!(text.contains("test diagnostic"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn file_logs_append_and_reject_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let path = std::env::temp_dir().join(format!("enclo-log-test-{}", std::process::id()));
        Target::File
            .open(&path)
            .unwrap()
            .write_all(b"first\n")
            .unwrap();
        Target::File
            .open(&path)
            .unwrap()
            .write_all(b"second\n")
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first\nsecond\n");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let link = path.with_extension("link");
        symlink(&path, &link).unwrap();
        assert!(Target::File.open(&link).is_err());
        std::fs::remove_file(link).unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
