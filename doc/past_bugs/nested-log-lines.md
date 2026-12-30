# Debug builds crashed on a log line inside of another one

**Only partly fixed**, in `LogFilter` of `meshy-client`: with the fix, `meshyd` still panicked in the E2E
tests on littleworker (see `bugs.txt`). It came with the log level for reports, in 0.3.1.

**Seen:** in E2E tests, `meshyd` ended now and then with a panic in `layer_filters/mod.rs` of
`tracing-subscriber`, and "thread panicked while processing panic". The tests after it failed
with "meshyd isn't running" or waited in vain for paths. Only builds with debug assertions have
that check, so the E2E tests and the debug app, but no release.

**One cause:** each log has its own filter. A line that every log wants ("always") skips the
filters, but `tracing-subscriber` still counts it as if it had passed them. If such a line is
logged while the text of another one is made, the count of the outer line drops to 0. When only
some logs want that outer line, the check fails.

**Proven:** a unit test of `LogFilter` with these two lines panics at the same place. Which lines
of libtelio it was in the E2E test isn't known, as the message about the panic got lost.

**Fix:** `LogFilter` answers "sometimes" instead of "always". Then every line passes the filters.

**Learned:** a crash of a node looks like a problem with paths in the tests after it. Search the
logs of the nodes for `panicked` first.
