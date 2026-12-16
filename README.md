# tronk-estate

Estate-as-code for [Fly.io](https://fly.io): declare your apps in one
`estate.toml`, then see where reality has drifted, what it costs, and deploy
safely. A small Terraform-style "declare, plan, apply" loop, written in Rust
with **no dependencies** (std only, enforced in CI).

It drives the tools you already have: the `fly` CLI's `--json` output,
`gh` for GitHub, and `curl`. DNS checks use its own small resolver client.

| Command | What it does | Changes anything? |
|---|---|---|
| `validate` | Checks `estate.toml` parses (unknown keys are errors) and meets the rules below. Offline: for CI on the repo that holds your estate. | No |
| `plan [APP] [--json]` | Compares three layers: `estate.toml` (intent), each repo's `fly.toml` on GitHub (what the next deploy applies) and the live machines (what runs). Flags any always-on app without a written reason. | No |
| `cost [--json]` | Monthly cost from live state × the prices in `estate.toml`. Sleeping machines are shown as a range, not guessed. | No |
| `dns [ZONE]` | Declared records vs what actually resolves. Reports only. | No |
| `apply APP [--pr]` | Shows the `fly.toml` change that would match the estate; `--pr` opens it as a pull request. Merging stays a human step. | A PR only |
| `deploy APP [--yes]` | Fresh clone of the default branch → refuses if `fly.toml` ≠ estate → runs the app's backup workflow and snapshots its volumes → `fly deploy --remote-only` → waits for the health URL → re-checks drift → `fly agent stop`. Without `--yes` it only prints the steps. | Yes, with `--yes` |

Exit codes: `0` in step, `2` drift **or something it couldn't check** (never
reported as clean), `1` error.

## Quick start

    cargo build --release
    cp examples/estate.toml estate.toml      # describe your own apps
    ./target/release/tronk-estate plan
    ./target/release/tronk-estate cost

It reads `--estate FILE` if given, else `./estate.toml`, else
`$TRONK_ESTATE_FILE`, else `~/.config/tronk-estate/estate.toml`.

You need `fly` (logged in) and, for `fly.toml` checks and `apply --pr`, `gh`
(logged in). See [`examples/estate.toml`](examples/estate.toml) for every key.

## Rules it enforces

- **Secrets by name only.** It compares secret names; values never pass through it.
- **`always_on = true` needs `why_always_on`.** An app that runs all day costs
  money every hour, so it needs a written reason.
- **Prices carry `source` and `checked`.** Fly changes its prices; re-check them.
- **Build secrets by source, never value.** `build_secrets = ["gh_token=gh"]`
  passes `gh auth token` as the BuildKit secret `gh_token` at deploy;
  `"id=env:VAR"` reads an environment variable instead. No other sources, so
  estate.toml can't run commands. flyctl takes the value on its command line,
  so other users on a shared machine could see it in `ps` during the build.
- **Unknown keys are errors**, so a typo can't silently do nothing.

## Testing

    cargo test       # unit tests + end-to-end runs against saved, made-up Fly state

`--from DIR` runs `plan`, `cost` and `apply` against saved JSON instead of the
live fleet (see `tests/fixtures/sample/`).

## Licence

MIT. See [LICENSE](LICENSE).
