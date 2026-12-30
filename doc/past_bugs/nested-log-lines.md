# Debug builds crashed while logging

In `LogFilter` of `meshy-client`. It came with the log level for reports, in 0.3.1.

**Seen:** in E2E tests, `meshyd` ended now and then with a panic in `layer_filters/mod.rs` of
`tracing-subscriber`, and "thread panicked while processing panic". The tests after it failed
with "meshyd isn't running" or waited in vain for paths. Only builds with debug assertions have
that check, so the E2E tests and the debug app, but no release.

**How `tracing` works:** it asks all filters about a line, remembers their answers for this thread,
then makes the text, and then writes the line. `LogFilter` has to ask again before writing, as the
answers can be lost in between. It did so in `Filter::event_enabled`, whose "no" is added to the
remembered answers. If those are gone, the check fails.

**Two ways to lose them:**

- A line is logged while the text of another one is made, and every log wants it ("always"). It
  skips the filters, but is counted as if it had passed them.
- Making the text waits (`.await`), and the task goes on in another thread. libtelio has one such
  line, "Peer ... has not rxed anything for", in `should_resend_call_me_maybe_request`.

**Proven:** a unit test for each, which panicked at the same place. For the second one also a
stack trace of the debug app, which went through that function.

**Fix:** `LogFilter::around` asks again in a layer of its own, which doesn't touch the remembered
answers. And the filter answers "sometimes" instead of "always", or a line inside of another
one could be missing in some logs.

**Learned:**

- A crash of a node looks like a problem with paths in the tests after it. Search the logs of the
  nodes for `panicked` first.
- Our panic hook logged the panic before printing it. As logging was what failed, the first
  message was lost, and the line in the output was from the second panic. Now it prints first.
  That doesn't help on Android, where the output goes nowhere.
