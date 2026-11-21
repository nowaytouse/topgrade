# Nyamiiko Headfixes

English · [简体中文](README.zh-CN.md)

## How do I install these formulae?

`brew install nyamiiko/headfixes/<formula>`

Or `brew tap nyamiiko/headfixes` and then `brew install <formula>`.

Or, in a `brew bundle` `Brewfile`:

```ruby
tap "nyamiiko/headfixes"
brew "<formula>"
```

## Documentation

`brew help`, `man brew` or check [Homebrew's documentation](https://docs.brew.sh).

## Upstream updates

The scheduled bump job lets Homebrew check each tracked formula for a new stable
release and open a review PR. Homebrew's parsed stable specification determines
eligibility, including formulae with both stable and HEAD builds. HEAD-only
formulae are listed in the summary and bypass the stable bump operation.
The Actions summary lists each formula separately.
A failed check leaves the job red and the next formula can proceed once the tap
checkout has been verified. A changed checkout stops the job for review.
HEAD-only formulae follow their upstream branches through `brew upgrade --fetch-HEAD`.

Run `python3 scripts/test-autobump.py` for the synthetic dispatch and failure tests.

## CI and publishing

The [test-bot workflow](.github/workflows/tests-desktop.yml) checks tap syntax on
macOS 26. Pull requests also test formulae. Check the Actions run for the results
and any bottle artifacts. The [upstream bump workflow](.github/workflows/autobump.yml)
opens review PRs. The [bottle publishing workflow](.github/workflows/publish.yml)
is started manually for a pull request.
