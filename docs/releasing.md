# Releases and updates

How a version gets from `main` to people's Macs: `scripts/release-macos.sh`,
the Sparkle feed `site/appcast.xml`, and the updater in the app
(`crates/visor/src/updates.rs`). Only macOS has releases and updates.

## How it works

**The updater.** The packaged app carries `Sparkle.framework`, and the feed's
URL and public key in its `Info.plist`. `Updater::start` loads the framework
at launch and returns nothing outside an app bundle, so `cargo run` has no
updater, no *Check for Updates…* and no *Get release candidates* switch.

**Release candidates.** A version like `0.10.0-rc.1` is one. It's in the same
feed as every other version, in a channel named `rc`. Sparkle ignores a
channel unless the updater's delegate names it in `allowedChannelsForUpdater:`,
which `Delegate` does when *Get release candidates* is on. Stable versions are
in no channel, so everyone sees them: someone on a candidate gets the final
version whatever the switch says. Turning the switch off doesn't go back to an
older version.

`Settings::release_candidates` is `None` until someone chooses. Running a
packaged candidate with no choice made saves "on"
(`settle_release_candidates`), so they get the next candidates too, and still
do after the final version replaces it.

**Releasing.** Set the version in `Cargo.toml`, add its section to
`CHANGELOG.md`, commit, push, then:

```sh
scripts/release-macos.sh --dry-run   # what would be released; builds nothing
scripts/release-macos.sh             # build, sign, notarize; stage the site with the new feed
scripts/release-macos.sh --publish   # all of it, and publish
```

| | Stable (`0.10.0`) | Candidate (`0.10.0-rc.1`) |
|---|---|---|
| GitHub | latest release | pre-release |
| Feed | default channel, everyone | `rc` channel |
| Site deployed | this commit's `site/` | the last stable tag's `site/`, with the new feed |
| Notes | `## 0.10.0` in the changelog | `## 0.10.0-rc.1`, or else `## 0.10.0` |

**From another branch.** To release a fix without what `main` already has,
branch `release-<version>` off the last stable tag and publish from there. The
feed is still taken from `main` and committed back to it, from a temporary
worktree, so `main` always has the whole feed. Bring the version's section of
`CHANGELOG.md` to `main` yourself, taking what it released out of *Unreleased*
there, or the next version announces it again.

## Invariants

- **Every candidate's `CFBundleVersion` is written `0.10.0rc1`**, with
  `0.10.0-rc.1` only in `CFBundleShortVersionString` (what people see).
  `package-macos.sh` does it. Sparkle orders versions by `CFBundleVersion`, and
  ignores what follows a dash: with `0.10.0-rc.1` there, nobody on it would be
  offered `rc.2` or `0.10.0`.
- **Everything in the app is built for the oldest macOS Visor runs on**
  (`LSMinimumSystemVersion`), or it may not start there. `package-macos.sh`
  refuses anything newer. So `build-ffmpeg-macos.sh` builds the codec libraries
  from source: Homebrew's are for the macOS of the Mac they're installed on.
  Versions up to `0.10.0-rc.2` had them.
- **The channel's name is the same in `updates.rs` (`channels`) and
  `release-macos.sh`.** Otherwise candidates reach no one.
- **A candidate doesn't deploy its own `site/`.** The site describes the version
  its Download button gives.
- **No check without a yes.** Visor goes online only for those who let Sparkle
  check automatically, or choose *Check for Updates…*; the site promises it.
  Sparkle checks at once when its allowed channels change after it starts, even
  if automatic checks are off. So `Updater::start` gives the delegate the choice
  first, `reset_cycle` does nothing unless automatic checks are on, and the
  delegate refuses any check in the background without them (`may_check`).
- **Releases only go up.** The script refuses a version that isn't newer than the
  last stable one, which would take the site and its Download button back.

## Gotchas

- Sparkle holds its delegate weakly; `Updater` has to keep it.
- A packaged app and a development build share one `settings.json`. Only the
  packaged one, where there's an updater, turns candidates on for a candidate.
- An update Sparkle has already downloaded is offered again without looking at
  the feed, so a downloaded candidate can still come up after the switch is
  turned off.
- Versions up to 0.9.0 have no switch. They never see candidates.
- The feed's `sparkle:version` is the `CFBundleVersion`, so a search for
  `0.10.0-rc.1` there finds the `shortVersionString` and links only.

## Tests

`settings.rs` and `updates.rs` test the choice and the channels. Ordering and
the feed need a packaged app: change a copy's `CFBundleIdentifier` (so it
doesn't touch your own Visor's update settings), `SUFeedURL` and
`SUPublicEDKey`, sign it again, and serve a feed on localhost. Count its
requests with automatic checks refused (`SUEnableAutomaticChecks` false) and not
yet asked about (no such key), not only with them on.
