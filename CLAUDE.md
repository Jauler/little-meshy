# little-meshy

Lightweight P2P mesh VPN for personal use, with access to LANs behind nodes.
Rust core and daemon on top of a patched libtelio; Kotlin only for a thin Android app.
Platforms: Linux first, then Android, maybe Windows.

## Before changing anything

Read `doc/README.md` and the docs it lists for the area you are touching. They hold
decisions, reasons and pitfalls that the code doesn't show. If your change makes a
doc wrong, or involves a decision worth keeping, update `doc/` in the same change.

## Checking changes

`./dev check` has to pass before a commit. When nodes might behave differently, the E2E tests
have to pass too, with `--android` for changes to core or the app. See `doc/testing.md`.

**One complete E2E run per change**, as everyone waits for the same computer: merge `main` first,
then run it on what will be pushed. Until then, run only the tests that concern the change
(`-k`). Don't repeat it after the push, GitHub does. Details: `doc/testing.md`, "How often".

Several sessions share this computer, its build cache and the names of the E2E containers. So
run the slow things on littleworker, where each checkout has its own:
`./dev on root@100.64.1.10 e2e --android`. **Use this mesh address, not its LAN name**, so that
our own network gets real use. If the mesh doesn't work, that's a finding: collect evidence on
both ends first (`meshy status`, `journalctl -u meshyd`, the hub's page), note it in `bugs.txt`
or fix it, and only then go on with `root@littleworker`.

## libtelio submodule

- Our patches live on its `meshy` branch, based on v8.1.3. Keep them few and small;
  anything that can live in our own crates should.
- Commit inside `libtelio/` first, then commit the submodule update here separately.
- `libfirewall` is not used, so libtelio's `allow_*` peer flags enforce nothing.

## Hunting bugs

Look in `doc/past_bugs/` first: the same cause may have been found before. When you find a
root cause that wasn't obvious, add it there in the same change as the fix. Prove a cause
with logs or a reproduction before fixing it; don't stop at an explanation that merely fits.

## Tracking

`ideas.txt` and `bugs.txt` are the project tracker, one item per line. Add bugs you
find but don't fix, and delete an item in the same change that finishes it.
