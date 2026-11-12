# Nyamiiko Headfixes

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
release and open a review PR. The Actions summary lists each formula separately.
A failed check leaves the job red and the next formula can proceed once the tap
checkout has been verified. A changed checkout stops the job for review.
HEAD-only formulae follow their upstream branches through `brew upgrade --fetch-HEAD`.
