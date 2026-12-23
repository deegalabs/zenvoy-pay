# Contributing

## Language

Everything in the repository is English: code, comments, docs, commit messages, PRs, issues.

## Commits

- **Conventional Commits**: `type(scope): summary` in the imperative, ≤ 72 chars.
  - Types: `feat`, `fix`, `docs`, `test`, `refactor`, `perf`, `chore`, `ci`, `build`.
  - Scopes: the crate or directory name, such as `pay-core`, `bsc-settle`, `facilitator`, `contracts`, `pay-page`, `spec`, `deploy`, `spikes` or `adr`; `deps` or `license`; or omit.
- **Small and frequent**: one logical change per commit, committed as soon as it builds and its tests pass.
- Body explains *why*, and cites evidence (transaction id, test name) when it makes a claim.
- **AI use**: AI-assisted commits carry a `Co-Authored-By:` trailer; see [AI use](#ai-use).

## Branches and PRs

- Branch from `main`, and open the pull request into `main`.
- Every PR fills in the checklist in [.github/pull_request_template.md](.github/pull_request_template.md).
- The commands to run are in the README, under [Checks](README.md#checks). The pull request says which ones ran, and at which commit.
- Actions are pinned by full commit SHA with the tag as a comment; `.github/ci/check-repo.sh` refuses one that is not.

## Releases

There is no release and no tag yet. A release tag is `vX.Y.Z`, signed, on a commit of the release branch, which is `main`. A maintainer creates it.

## Decisions and follow-ups

- Architectural decisions: a new record in [docs/adr/](docs/adr/). Never silently rewrite an accepted record; amend with a dated note or supersede.
- The protocol rules belong to [spec/v1.md](spec/v1.md), and the shared values to [spec/vectors/](spec/vectors/). Code and docs link to them and do not restate them.
- Anything deferred becomes a GitHub issue. No orphan TODOs.
- Claims about security, speed or privacy need evidence next to them: a test, a measurement in [docs/spikes/](docs/spikes/), or a transaction in [evidence/PROOF.md](evidence/PROOF.md).

## AI use

- A commit prepared with the help of an AI tool **must** carry a `Co-Authored-By:` trailer naming the AI system and its version, e.g. `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`; use the bare form `Co-Authored-By: Claude <noreply@anthropic.com>` only if the version is unknown. A commit written by hand carries none. Do not add a "Generated with …" line.
- Commits and pull requests carry no link to an AI session or conversation. A session can hold more than the change shows, and a link in the history cannot be withdrawn; the repository's tool configuration keeps session links off.
- The author of a commit is the person who directed and reviewed the work, under their own identity. Nobody commits under another person's name. The human author is solely responsible for the change; "the AI generated it" is not a justification in review.
- Pull requests state AI use in the description: the tool, the scope (what it wrote: code, tests, docs, the PR text), who reviewed it, and which automated reviews or audits were run.
- Issues, ADRs and docs carry no in-text marker; the commit trailer and this policy cover them. Public texts (posts, proposals) carry a standing statement of AI use and are signed by a person.
