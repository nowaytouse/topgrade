# Nyamiiko Headfixes

English · [简体中文](README.zh-CN.md)

## How do I install these formulae?

`brew install nyamiiko/headfixes/<formula>`

Or `brew tap nyamiiko/headfixes https://github.com/nowaytouse/topgrade.git` and then `brew install <formula>`.

Or, in a `brew bundle` `Brewfile`:

```ruby
tap "nyamiiko/headfixes", "https://github.com/nowaytouse/topgrade.git"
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

Run `python3 packaging/homebrew/scripts/test-autobump.py` for the synthetic dispatch and failure tests.

## Validation

The fork checks formula syntax and the stable-update dispatcher in its [Check workflow](../../.github/workflows/check.yml). The [scheduled update workflow](../../.github/workflows/formula-updates.yml) opens reviewed stable-version PRs. The historical bottle workflows are retained under this directory.
