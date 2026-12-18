use tracing::Span;

pub fn spawn_blocking_in_current_span<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    let current_span = Span::current();
    if crate::sim::is_active() {
        // a simulation runs everything on its one thread, in an order fixed by its seed
        return tokio::spawn(async move { current_span.in_scope(f) });
    }
    #[allow(clippy::disallowed_methods)]
    tokio::task::spawn_blocking(move || current_span.in_scope(f))
}
