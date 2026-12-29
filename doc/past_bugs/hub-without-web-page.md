# The hub was deployed without its web page

Worked around in `dev` and `crates/meshy-hub/build.rs`. The cause itself is still in `bugs.txt`.

**Seen:** the hub's image was built without any error, but had no web page.

**Root cause:** checkouts of this repo in several folders share the volume `meshy-build-cache`.
Cargo took the result of another checkout, which had no web page, for its own.

**Fix:** `./dev hub` builds the hub's crates anew, and stops if the page is missing.

**Learned:** when a build doesn't match the source, suspect the shared cache. A copy with a
cache volume of its own shows whether that is it.
