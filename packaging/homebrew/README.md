# Nyamiiko Headfixes

## How do I install these formulae?

`brew install nyamiiko/headfixes/<formula>`

Or `brew tap nyamiiko/headfixes` and then `brew install <formula>`.

Or, in a `brew bundle` `Brewfile`:

```ruby
tap "nyamiiko/headfixes"
brew "<formula>"
```

## Upstream updates and CI

The daily `brew bump` workflow checks stable releases with Homebrew livecheck and
opens formula update pull requests with `--bump-synced`. It can also be started
manually from the Actions page. HEAD-only formulae keep their upstream Git branch
and are updated on an installed machine with `brew upgrade --fetch-HEAD`.

Autobump updates release metadata; it does not replace these patched formulae
with homebrew/core files. Changes to upstream build logic and dependencies must
be reviewed while preserving the local HEAD fixes and tests.

Linux jobs explicitly select the last successful Ubuntu 24.04 baseline, avoiding
unvalidated changes during the `ubuntu-latest` migration. Homebrew actions are
pinned to release commits and weekly grouped Dependabot pull requests maintain
those pins.

If GitHub reports that a job was not started because payments failed or a
spending limit was reached, no workflow step has run. The account owner must
resolve the billing restriction in GitHub Billing and plans before hosted CI can
validate the change. After that, run `brew bump` manually and check its result;
changing runners or retrying repeatedly cannot resolve the account restriction.

## Documentation

`brew help`, `man brew` or check [Homebrew's documentation](https://docs.brew.sh).
