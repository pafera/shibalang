//! Layers on a registry write the lines `tracing-subscriber` writes.

use std::io;
use std::sync::{Arc, Mutex};

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

#[derive(Clone, Default)]
struct Kept(Arc<Mutex<Vec<u8>>>);

impl io::Write for Kept {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn subscriber<W>(
    filter: EnvFilter,
    writer: W,
) -> impl tracing::Subscriber + for<'a> LookupSpan<'a> + Send + Sync
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    tracing_subscriber::registry().with(filter).with(
        tracing_subscriber::fmt::layer()
            .without_time()
            .with_ansi(false)
            .with_writer(writer),
    )
}

fn main() {
    std::env::set_var("RUST_LOG", "warn,app::db=debug,quiet=off");
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "off".into());
    let kept = Kept::default();
    let writer = kept.clone();
    subscriber(filter, move || writer.clone()).init();
    tracing::info!(target: "app::web", "left out");
    tracing::warn!(target: "app::web", code = 7, "slow");
    tracing::debug!(target: "app::db", name = "a b", "query {}", 1);
    tracing::trace!(target: "app::db", "left out");
    tracing::error!(target: "quiet", "left out");
    tracing::error!(target: "other", ok = true, at = ?Some(1), "failed");
    print!("{}", String::from_utf8_lossy(&kept.0.lock().unwrap()));
    let again = subscriber(EnvFilter::new("info"), io::stdout).try_init();
    println!("{}", again.is_err());
}
