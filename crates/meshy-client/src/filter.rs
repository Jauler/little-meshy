use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard};

use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::Interest;
use tracing::{Event, Metadata, Subscriber};
use tracing_subscriber::layer::{Context, Filter};
use tracing_subscriber::EnvFilter;

/// Asks the filter again once the text of a line is made. If making it logs another line, the
/// answers for the first one are lost, and it would get through every filter.
///
/// Clones share the filter, so it can be replaced while it's in use.
#[derive(Clone)]
pub struct LogFilter(Arc<RwLock<EnvFilter>>);

impl LogFilter {
    pub fn new(filter: EnvFilter) -> Self {
        Self(Arc::new(RwLock::new(filter)))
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

impl<S: Subscriber> Filter<S> for LogFilter {
    fn event_enabled(&self, event: &Event<'_>, context: &Context<'_, S>) -> bool {
        Filter::<S>::enabled(&*self.get(), event.metadata(), context)
    }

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
    use std::io;
    use std::sync::{Arc, Mutex};

    use tracing::{debug, debug_span, info};
    use tracing_subscriber::prelude::*;

    use super::*;

    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Lines {
        fn write(&mut self, text: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend(text);
            Ok(text.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn logged(filter: &str) -> String {
        let filter = LogFilter::new(EnvFilter::new(filter));
        logged_by(&filter, || ())
    }

    fn logged_by(filter: &LogFilter, then: impl Fn()) -> String {
        // While one thread meets a line of code for the first time, tracing lets others pass it
        // before their filter knows about it
        static ONE_BY_ONE: Mutex<()> = Mutex::new(());
        let _guard = ONE_BY_ONE.lock().unwrap_or_else(|e| e.into_inner());
        let lines = Lines::default();
        let writer = lines.clone();
        let layer = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .with_filter(filter.clone());
        // The other layer wants everything, so lines aren't dropped early
        let all = tracing_subscriber::fmt::layer()
            .with_writer(io::sink)
            .with_filter(LogFilter::new(EnvFilter::new("debug")));
        let log = tracing_subscriber::registry().with(vec![layer.boxed(), all.boxed()]);
        tracing::subscriber::with_default(log, || {
            let nested = || {
                debug!("inside");
                5
            };
            debug!("detail {}", nested());
            info!("news {}", nested());
            debug_span!("work").in_scope(|| debug!("at work {}", nested()));
            then();
        });
        let text = lines.0.lock().unwrap().clone();
        String::from_utf8(text).unwrap()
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
}
