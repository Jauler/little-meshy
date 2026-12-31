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

## Writing for human readers

Who will read a text decides how to write it. When both people and agents read it, write it
for people.

| Written for | Texts |
|---|---|
| **People**, this section applies | `README.md`, and parts of `doc/` that it sends people to, such as "On a server" in `doc/hub.md` |
| | What users see: the hub's web page, the Android app, notifications, the output, errors and help of `meshy` and `meshy-hub`, comments in the settings files and examples that we install |
| | Release notes, pull requests, issues, and the text of commit messages below the title |
| | Plans, reports, reviews, questions and answers for the project owner, also in the chat |
| | `bugs.txt` and `ideas.txt`, which the project owner reads and edits. Each item stays on one line, but may have several sentences |
| **Agents**, this section doesn't apply | `CLAUDE.md` and the rest of `doc/`, including `doc/past_bugs/`. `doc/README.md` says how to write those |
| | Messages between agent sessions, and instructions for agents |
| **Neither**, as it's code | Code, its comments, tests and scripts. For log messages see `doc/logging.md` |

Text for agents may be dense and use names from the code. It still has to be exact, and say how
a claim is known.

For people, this applies to everything of a non-trivial size. Labels, buttons and other short
texts follow the conventions of their place, but use the same plain words. Where a document type
has a template or its own conventions, follow them and apply this section to the text inside.

Text is hard to understand when it packs too much into each sentence and
leaves the reader to unpack it. Assume the reader is a colleague from
another team who was not part of the work or the conversation behind this
text. They may read it months later, and they may act on it without being
able to ask you anything. They are technically capable, but they do not
know the names that came up along the way, and English may not be their
first language. Write so that this reader understands each sentence on the
first pass. Clarity matters more than brevity: a somewhat longer text that
is read once is better than a short one that has to be read three times.

In practice:

- State literally what happened, what is proposed, or what is required:
  who or what did it, to what, and when. Write "the change removed the
  index, so queries timed out", not "the change woke up a latent
  bottleneck". Metaphors and personified things make the reader translate,
  and they hide the actor.
- Prefer verbs to nouns made from verbs, and name the actor. Write "we
  decided", not "a decision was made"; "the on-call engineer restarted the
  database", not "a database restart was performed". Use the passive only
  when the actor is unknown or does not matter.
- Write full sentences and keep the small words: articles, "because",
  "so", "but", and the "that" in phrases such as "the option that the team
  rejected". They cost little and they tell the reader how the ideas
  connect.
- Keep the subject close to its verb and give each sentence one main
  point. When something is complex, explain it in several plain sentences
  instead of one dense sentence. Repeating a term is fine when it helps.
- Unpack chains of three or more nouns. Write "the process for approving
  changes to customer data", not "the customer data change approval
  process", unless the chain is an established name that the reader knows.
- Prefer plain words. Choose the most common word that says exactly what
  you mean: "use", not "leverage"; "before", not "prior to". Avoid idioms
  and slang. Keep a technical term when it is the precise name for
  something, and explain it if a reader from another team might not know
  it. The goal is to be understood, not to sound expert.
- Use terms the reader already knows: names used in the organization, in
  the source material, or in standard usage. If a label was coined during
  the work, replace it with a description. If a new term is really needed,
  define it once and then use the same term every time.
- Expand an acronym or abbreviation the first time you use it, unless
  every intended reader knows it.
- Use nouns as nouns. Write "add it to the calendar", not "calendar it".
- Start with what the reader most needs: the conclusion, the decision, the
  proposal, or the current state. Then give the supporting detail. Leave
  out the story of how you got there unless the reader needs it to trust
  the result.
- Separate what is known from what is assumed or inferred, and say what
  the evidence is.

Before finishing, reread the text as that reader and rewrite any sentence
they would have to read twice.

In other languages, including Polish, the aim is the same. The rules about
articles and "that" are specific to English, so apply the equivalent for
that language. In Polish, for example, avoid long chains of nouns in the
genitive and prefer verbs to verbal nouns.
