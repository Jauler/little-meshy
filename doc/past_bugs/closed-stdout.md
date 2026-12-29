# libtelio panicked when stdout was closed

Fixed in libtelio, "Log task start and stop instead of printing it".

**Seen:** a panic in libtelio when tasks started or stopped.

**Root cause:** it printed those messages with `println!`, which panics when it can't write,
as when the other end of a pipe is gone.

**Fix:** use the log.

**Learned:** no `println!` in anything that runs as a daemon or library.
