# Instructions for agents

This is the primary file for all agents. `CLAUDE.md` and `.cursor/rules/penny-pilot.mdc` point to it.
Make changes here, not in those files.

## Language

Use ASD-STE100 Simplified Technical English (STE) in documents and in all messages to the user.
See [the writing rules](docs/app-guide.md#11-writing-rules).

## Where to look

| To find | Read |
|---------|------|
| What the application does, its terms and its money rules | [docs/app-guide.md](docs/app-guide.md) |
| Which file contains a subject | [docs/app-guide.md, section 5](docs/app-guide.md#5-where-to-find-the-code) |
| Installation, settings, backups, upgrades | [README.md](README.md) |
| API routes | [api/openapi.yaml](api/openapi.yaml) |
| Next.js rules. Read them before you change `web/` | [web/AGENTS.md](web/AGENTS.md) |

## Rules for work

- Answer the questions of the user before you do other work.
- Find the cause first. Think about the full system, not only the screen in the report.
- Do not commit, push, tag or release until the user tells you to.
- Use one branch and one pull request. Each pull request goes to `main`.
- Make a release tag only from `main`, after the merge.
- Ask before you install software or change the computer of the user.

## Rules for data

- Do not show the contents of `.env` files.
- Do not open, print or commit personal statements, exports or `docs/statements/`.
- Use invented data in tests and examples.
- Do not change the data of the user in the development database. Use a different database for manual tests.
- Add files to a commit by name. Do not use `git add -A`.

## Rules for code

- Store money as whole minor units.
- Limit each query to the signed-in user.
- Do not edit a migration that is released. Add a new one with the next number.
- A migration must let the previous version continue to operate. Add things. Do not remove or rename them.
- Describe each new route in `api/openapi.yaml`. A test checks this.
- Do not set a manual limit on an amount to hide a layout problem.
- Make touch targets a minimum of 44 pixels high.
- Write error messages that tell the user what to do.

## Checks

The API tests need PostgreSQL. Start it with Docker:

```bash
docker compose -f docker-compose.yml -f docker-compose.dev.yml up -d db rustfs redis
```

API, in `api/`:

```bash
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

Web, in `web/`:

```bash
npm run lint && npx tsc --noEmit && npm run build
```

Full installation, upgrade and restore. This builds on images that you make first (see the start of the file):

```bash
ops/test-stack.sh
```

`cargo test` does not build the development program. Use `cargo build` before you start `target/debug/fin-api`.
After you add a migration, change the date of `api/src/main.rs` (`touch`), so that the build includes it.
