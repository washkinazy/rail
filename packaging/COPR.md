# Releases and COPR

Release Please updates `VERSION`, Cargo metadata, the release manifest, and
`packaging/rail.spec`. Once the generated release PR merges, Actions queues
its `vX.Y.Z` tag for an SCM build in `washkinazy/wayland-utils` when the
`COPR_PUBLISH_ENABLED` repository variable is `true`. COPR builds from the tag
using rpkg. Networking is requested for that build to fetch locked crates.

The repository needs the existing `RELEASE_PLEASE_TOKEN` and a `COPR_CONFIG`
Actions secret containing the COPR API client configuration for an account with
permission to build in `washkinazy/wayland-utils`. The workflow stores these
credentials in a private file and removes it on exit.

Cargo, code, and packaging changes run the Fedora build matrix, including RPM
build and package tests. Generated version-only PRs still validate release
metadata. Markdown-only changes use the fast check and skip release automation.

For a rebuild, run **Actions → Build COPR release** from main and enter an
existing release tag that includes this packaging. Actions confirms submission.
Check the COPR build for completion and published artifacts.
