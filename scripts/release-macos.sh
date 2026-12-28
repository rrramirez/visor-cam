#!/usr/bin/env bash
# Builds a release and updates the Sparkle feed:
#
#   scripts/release-macos.sh            # package, sign the update, stage the site with the new feed
#   scripts/release-macos.sh --publish  # ...and create the GitHub release, deploy the site
#   scripts/release-macos.sh --dry-run  # only say what would be released; builds nothing
#
# The version comes from Cargo.toml; bump it first, and add its section to
# CHANGELOG.md (the release notes). Release from main, or from a release-*
# branch to leave out what main already has.
#
# A version like 0.10.0-rc.1 is a release candidate: a GitHub pre-release, in
# the feed's "rc" channel, which only those who turned on "Get release
# candidates" see. Its notes are its own section of CHANGELOG.md, or without
# one, the section of the version it is a candidate for. The site stays as the
# last stable release left it, so it doesn't offer what most can't download yet.
#
# Refuses to release a build that isn't signed with a Developer ID and
# notarized unless --adhoc is given (for testing only: macOS asks ad-hoc builds
# for permissions again after every update). The update itself is signed with
# the Sparkle key in the keychain (generate_keys --account com.rrramirez.visor).
set -euo pipefail

publish=false
adhoc=false
dry_run=false
for arg in "$@"; do
    case "$arg" in
        --publish) publish=true ;;
        --adhoc) adhoc=true ;;
        --dry-run) dry_run=true ;;
        *) echo "usage: $0 [--publish] [--adhoc] [--dry-run]" >&2; exit 2 ;;
    esac
done

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
repo="rrramirez/visor-cam"
tag="v$version"
commit="$(git rev-parse HEAD)"

rc=false
if [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+-rc\.[0-9]+$ ]]; then
    rc=true
elif [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "error: $version is neither like 0.10.0 nor like 0.10.0-rc.1" >&2
    exit 1
fi
final="${version%-rc.*}"
# As package-macos.sh writes it in CFBundleVersion, and so the feed.
build_version="${version/-rc./rc}"

git fetch -q --tags origin main
last_stable="$(git tag -l 'v*' | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sort -V | tail -1)"
# An older version would take the site and its Download button back with it.
if [ "$tag" != "$last_stable" ] &&
    [ "$(printf '%s\n' "$last_stable" "v$final" | sort -V | tail -1)" = "$last_stable" ]; then
    echo "error: $version isn't newer than the last release, $last_stable" >&2
    exit 1
fi

# The release notes are this version's section of CHANGELOG.md.
notes_file="$root/target/release-notes.md"
mkdir -p "$root/target"
notes_of() {
    awk -v heading="## $1" '
        $0 == heading { found = 1; next }
        found && /^## / { exit }
        found { print }
    ' CHANGELOG.md | sed -e '/./,$!d'
}
notes_of "$version" >"$notes_file"
if $rc && [ ! -s "$notes_file" ]; then
    notes_of "$final" >"$notes_file"
fi
[ -s "$notes_file" ] || {
    echo "error: CHANGELOG.md has no \"## $version\" section" >&2
    exit 1
}

# What gets deployed: this commit's site, or for a release candidate the last
# stable release's, with the feed that's on main (the release adds to it).
site_from="$commit"
if $rc; then site_from="$last_stable"; fi
staged="$root/target/release-site"
rm -rf "$staged"
mkdir -p "$staged"
git archive "$site_from" site | tar -x -C "$staged"
feed="$staged/site/appcast.xml"
git show origin/main:site/appcast.xml >"$feed"

if $rc; then
    channel=(--channel rc)
    kind=(--prerelease --latest=false)
else
    channel=()
    kind=(--latest)
fi

if $dry_run; then
    echo "Release:       $tag at $(git log -1 --format='%h %s')"
    echo "Build version: $build_version"
    echo "GitHub:        ${kind[*]}"
    echo "Feed channel:  $($rc && echo rc || echo "default (everyone)")"
    echo "Site:          from $($rc && echo "$last_stable" || echo "this commit"), staged in $staged/site"
    echo "Notes:         $notes_file, starting"
    head -3 "$notes_file" | cut -c1-100 | sed 's/^/               /'
    exit 0
fi

if $publish; then
    # GitHub tags the release at what is on GitHub, so that must be this.
    branch="$(git branch --show-current)"
    case "$branch" in
        main | release-*) ;;
        *) echo "error: release from main or a release-* branch, not \"$branch\"" >&2; exit 1 ;;
    esac
    [ -z "$(git status --porcelain)" ] || { echo "error: commit your changes first" >&2; exit 1; }
    git fetch -q origin "$branch"
    [ "$commit" = "$(git rev-parse FETCH_HEAD)" ] ||
        { echo "error: push $branch first (git push)" >&2; exit 1; }
fi

scripts/package-macos.sh
dmg="dist/Visor-$version.dmg"

if ! $adhoc; then
    signature="$(codesign -dvv dist/Visor.app 2>&1)"
    grep -q "Authority=Developer ID Application" <<<"$signature" || {
        echo "error: not signed with a Developer ID (pass --adhoc to release anyway)" >&2
        exit 1
    }
    xcrun stapler validate "$dmg" >/dev/null || {
        echo "error: the DMG isn't notarized (pass --adhoc to release anyway)" >&2
        exit 1
    }
fi

echo "==> Signing the update and adding it to the feed"
archives="$root/target/releases"
mkdir -p "$archives"
rm -f "$archives"/*.dmg
cp "$dmg" "$archives/"
# macOS's bash 3.2 calls an empty array unset, hence the ${channel[@]+...}.
target/sparkle/bin/generate_appcast \
    --account com.rrramirez.visor \
    ${channel[@]+"${channel[@]}"} \
    --download-url-prefix "https://github.com/$repo/releases/download/$tag/" \
    --link "https://visor-cam.pages.dev/" \
    -o "$feed" "$archives"
# Sparkle's update window shows the GitHub release notes.
notes="https://github.com/$repo/releases/tag/$tag"
grep -q "<sparkle:releaseNotesLink>$notes<" "$feed" ||
    perl -0pi -e "s|(<sparkle:version>\Q$build_version\E</sparkle:version>)|\$1\n            <sparkle:releaseNotesLink>$notes</sparkle:releaseNotesLink>|" "$feed"

# A copy with a fixed name, so the site's button can always link to
# releases/latest/download/Visor.dmg.
stable="$root/target/release-assets/Visor.dmg"
mkdir -p "$(dirname "$stable")"
cp "$dmg" "$stable"

if $publish; then
    echo "==> Publishing $tag"
    # The release (and its files) first, then the feed that points at them.
    gh release create "$tag" "$dmg" "$stable" --repo "$repo" --target "$commit" "${kind[@]}" \
        --title "Visor $version" --notes-file "$notes_file"
    scripts/deploy-site.sh "$staged/site"
    # The feed is kept on main, whichever branch this is, so the next release
    # adds to it. In a worktree of its own: this checkout stays as it is.
    git fetch -q origin main
    main="$(mktemp -d)/main"
    git worktree add -q --detach "$main" origin/main
    cp "$feed" "$main/site/appcast.xml"
    git -C "$main" add site/appcast.xml
    git -C "$main" commit -q -m "Release $version: update feed" \
        -m "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>
Claude-Session: https://claude.ai/code/session_013s7xb2wD6CNckNdeb1rn2s"
    git -C "$main" push -q origin HEAD:main
    git worktree remove --force "$main"
    echo "Released $tag. The feed is committed to main: git pull there."
else
    echo "Staged in $staged/site. Next: scripts/release-macos.sh --publish"
fi
