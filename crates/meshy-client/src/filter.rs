use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard};

use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Event, Metadata, Subscriber};
use tracing_subscriber::layer::{Context, Filter};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{EnvFilter, Layer};

/// What a log wants. Use it with [`around`](LogFilter::around), not with `with_filter`.
///
/// Clones share the filter, so it can be replaced while it's in use.
#[derive(Clone)]
pub struct LogFilter(Arc<RwLock<EnvFilter>>);

impl LogFilter {
    pub fn new(filter: EnvFilter) -> Self {
        Self(Arc::new(RwLock::new(filter)))
    }

    /// Asks the filter again once the text of a line is made, as `tracing` remembers the answers
    /// per thread. If making the text logs another line, or waits and goes on in another thread,
    /// they are lost, and the line would get through every filter.
    pub fn around<S>(self, layer: impl Layer<S>) -> impl Layer<S>
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        let filter = self.clone();
        Checked { layer, filter }.with_filter(self)
    }

    pub fn replace(&self, filter: EnvFilter) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = filter;
        // Each place in the code remembers whether anyone wants its lines
        tracing::callsite::rebuild_interest_cache();
    }

    fn get(&self) -> RwLockReadGuard<'_, EnvFilter> {
        self.0.read().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Asks again in `on_event`. `Filter::event_enabled` is made for that, but says no with the
/// remembered answers, and debug builds panic when those are lost. See
/// doc/past_bugs/nested-log-lines.md
struct Checked<L> {
    layer: L,
    filter: LogFilter,
}

impl<S: Subscriber, L: Layer<S>> Layer<S> for Checked<L> {
    fn on_event(&self, event: &Event<'_>, context: Context<'_, S>) {
        if Filter::<S>::enabled(&*self.filter.get(), event.metadata(), &context) {
            self.layer.on_event(event, context);
        }
    }

    // The rest that our logs use is only passed on
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        self.layer.on_new_span(attributes, id, context);
    }
    fn on_record(&self, id: &Id, values: &Record<'_>, context: Context<'_, S>) {
        self.layer.on_record(id, values, context);
    }
    fn on_enter(&self, id: &Id, context: Context<'_, S>) {
        self.layer.on_enter(id, context);
    }
    fn on_exit(&self, id: &Id, context: Context<'_, S>) {
        self.layer.on_exit(id, context);
    }
    fn on_close(&self, id: Id, context: Context<'_, S>) {
        self.layer.on_close(id, context);
    }
}

impl<S: Subscriber> Filter<S> for LogFilter {
    /// Never "always". Such lines skip the filters, which confuses tracing when making the text
    /// of another line logs one of them. See doc/past_bugs/nested-log-lines.md
    fn callsite_enabled(&self, data: &'static Metadata<'static>) -> Interest {
        let interest = Filter::<S>::callsite_enabled(&*self.get(), data);
        if interest.is_always() {
            return Interest::sometimes();
        }
        interest
    }

    // The rest only passes it on
    fn enabled(&self, data: &Metadata<'_>, context: &Context<'_, S>) -> bool {
        Filter::<S>::enabled(&*self.get(), data, context)
    }
    fn max_level_hint(&self) -> Option<LevelFilter> {
        Filter::<S>::max_level_hint(&*self.get())
    }
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, context: Context<'_, S>) {
        Filter::<S>::on_new_span(&*self.get(), attributes, id, context);
    }
    fn on_record(&self, id: &Id, values: &Record<'_>, context: Context<'_, S>) {
        Filter::<S>::on_record(&*self.get(), id, values, context);
    }
    fn on_enter(&self, id: &Id, context: Context<'_, S>) {
        Filter::<S>::on_enter(&*self.get(), id, context);
    }
    fn on_exit(&self, id: &Id, context: Context<'_, S>) {
        Filter::<S>::on_exit(&*self.get(), id, context);
    }
    fn on_close(&self, id: Id, context: Context<'_, S>) {
        Filter::<S>::on_close(&*self.get(), id, context);
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::io;
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::task::{self, Waker};

    use tracing::dispatcher::{with_default, Dispatch};
    use tracing::{debug, debug_span, info};
    use tracing_subscriber::prelude::*;

    use super::*;

    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl Lines {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    impl io::Write for Lines {
        fn write(&mut self, text: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend(text);
            Ok(text.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// While one thread meets a line of code for the first time, tracing lets others pass it
    /// before their filter knows about it
    fn one_by_one() -> MutexGuard<'static, ()> {
        static ONE_BY_ONE: Mutex<()> = Mutex::new(());
        ONE_BY_ONE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn logged(filter: &str) -> String {
        let filter = LogFilter::new(EnvFilter::new(filter));
        logged_by(&filter, || ())
    }

    fn logged_by(filter: &LogFilter, then: impl Fn()) -> String {
        let _guard = one_by_one();
        let lines = Lines::default();
        with_default(&log_to(&lines, filter), || {
            let nested = || {
                debug!("inside");
                5
            };
            debug!("detail {}", nested());
            info!("news {}", nested());
            debug_span!("work").in_scope(|| debug!("at work {}", nested()));
            then();
        });
        lines.text()
    }

    fn log_to(lines: &Lines, filter: &LogFilter) -> Dispatch {
        let writer = lines.clone();
        let layer = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(move || writer.clone());
        // The other layer wants everything, so lines aren't dropped early
        let all = tracing_subscriber::fmt::layer().with_writer(io::sink);
        let everything = LogFilter::new(EnvFilter::new("debug"));
        let layers = vec![
            filter.clone().around(layer).boxed(),
            everything.around(all).boxed(),
        ];
        tracing_subscriber::registry().with(layers).into()
    }

    #[test]
    fn a_line_logged_inside_another_one_changes_nothing() {
        let text = logged("info");
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.contains("news 5"), "{text}");
        let text = logged("debug");
        assert_eq!(text.lines().count(), 6, "{text}");
    }

    #[test]
    fn a_line_for_all_logs_inside_of_one_for_some_is_not_lost() {
        let filter = LogFilter::new(EnvFilter::new("info"));
        let text = logged_by(&filter, || {
            let nested = || {
                info!("for all");
                5
            };
            debug!("for some {}", nested());
        });
        assert!(text.contains("for all"), "{text}");
        assert!(!text.contains("for some"), "{text}");
    }

    #[test]
    fn it_can_be_replaced_while_in_use() {
        let filter = LogFilter::new(EnvFilter::new("info"));
        let text = logged_by(&filter, || {
            let line = |n| debug!("detail number {n}");
            line(1);
            filter.replace(EnvFilter::new("debug"));
            line(2);
            filter.replace(EnvFilter::new("info"));
            line(3);
        });
        assert!(text.contains("number 2"), "{text}");
        assert!(!text.contains("number 1"), "{text}");
        assert!(!text.contains("number 3"), "{text}");
    }

    #[test]
    fn spans_can_be_chosen() {
        let text = logged("off,[work]=debug");
        assert!(text.contains("at work 5"), "{text}");
        assert!(!text.contains("detail"), "{text}");
        assert!(!text.contains("news"), "{text}");
    }

    #[test]
    fn a_line_can_wait_and_go_on_in_another_thread() {
        let _guard = one_by_one();
        let lines = Lines::default();
        let log = log_to(&lines, &LogFilter::new(EnvFilter::new("info")));
        let mut line = Box::pin(async {
            let later = || async {
                tokio::task::yield_now().await;
                5
            };
            debug!("detail {}", later().await);
            info!("news {}", later().await);
        });
        let mut go_on = || {
            with_default(&log, || {
                let mut context = task::Context::from_waker(Waker::noop());
                line.as_mut().poll(&mut context).is_ready()
            })
        };
        assert!(!go_on());
        std::thread::scope(|s| assert!(!s.spawn(&mut go_on).join().unwrap()));
        std::thread::scope(|s| assert!(s.spawn(&mut go_on).join().unwrap()));
        let text = lines.text();
        assert!(text.contains("news 5"), "{text}");
        assert!(!text.contains("detail"), "{text}");
    }
}
