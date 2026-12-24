Each pull request with a change that users notice puts its entry here, in a file of its own: `changelog.d/<short-name>.md`.
It holds the usual headings (`### Added`, `### Changed`, `### Deprecated`, `### Removed`, `### Fixed`, `### Security`) and bullets, with links as they would be in `CHANGELOG.md`.
Pull requests don't touch `CHANGELOG.md`; before a release `tools/release.sh fold` puts all entries under `[Unreleased]` there and deletes the files.
