# Stile — Agent Guidelines

Read `manifesto.md`, `docs/proposal.md` and `docs/architecture.md` before substantial changes. See `agent-environment.md` for local River and toolchain paths/flags.

## Constraints

- Rust for all Stile implementation code.
- Use River as the compositor. Do not duplicate compositor functionality.
- Count production Rust under `src/`. Target 6,000 code lines with a hard cap of 10,000.
- No handwritten file may exceed 1,000 physical lines.
- Pin the Rust toolchain and commit `Cargo.lock`.

## Design

- Prefer simple, general solutions that scale over complex solutions to individual cases.
- Fix root causes, not symptoms. Avoid special-case patches and arbitrary heuristics.
- Generalise mechanisms, not hypothetical requirements.
- Maintain one authoritative representation of state and one implementation of each operation.
- Reuse existing libraries and desktop utilities.
- Avoid speculative abstractions, dependencies, frameworks and configuration options.
- No backward compatibility requirement during initial development. Delete superseded code and interfaces.
- Do not circumvent code-size limits by moving complexity elsewhere.

## Engineering

- Follow the `engineering-discipline` skill when available.
- Implement small, independently testable vertical slices.
- Decompose oversized issues into blocking tasks.
- Test behaviour, invariants, failure cases and regressions.
- Keep local iteration fast. Run broader checks when justified.
- Run `scripts/all-checks.sh` before opening a PR. It checks formatting, size limits, Clippy and the default test suite.
- Never sacrifice correctness or tests to reduce production LOC.
- Distinguish verified behaviour from assumptions and planned functionality.

## Documentation

- Keep the architecture, configuration reference and CLI reference current.
- Update affected documentation and examples in the same change.
- Keep documentation concise, accurate and free of duplicated requirements.
- Do not commit generated artifacts, temporary outputs or test captures.

## Workflow

- Use a persistent remote branch per issue.
- Use Conventional Commits for commit descriptions and PR titles, for example `ci: run Rust checks on pull requests`.
- Push incremental commits.
- Squash onto main after verification and required review; delete the issue branch.
- Follow Tines Independent Engineering instructions when applicable.

Success is a smaller, more capable and understandable system—not more code, abstractions or features.
