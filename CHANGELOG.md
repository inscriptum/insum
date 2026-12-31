# Changelog

All notable changes to the `insum` CLI are documented in this file.
Format — Keep a Changelog; versioning — SemVer.

## [Unreleased]

### Added

- Create a new notebook with a title and optional text properties using `insum create --props`.
- Rename ordinary pages transactionally with revision checks and consistent manifest titles.
- Install a pinned, verified renderer kit separately with `insum install render-kit`.

### Changed

- CLI installation no longer downloads or bundles the renderer; existing adjacent kits remain supported.

### Fixed

- Support positional patch, minor and major goals and reject invalid or mixed release type forms before preparing a release.

### Documentation

- Record schema discovery and validation limits for plain page creation.

## [0.1.1] - 2026-12-12

### Fixed

- Read current plain and title document roots and validate pages against the plugin's document schema profiles.
- Avoid duplicate branch and pull request CI runs.

### Added

- Include shell and PowerShell installation commands in release notes.
- Local installation with renderer and automated release preparation.
- Automatic user PATH configuration for platform installers.

## [0.1.0] - 2026-12-05

### Added

- Initial release of the `insum` CLI.
- Read, search, validate, and edit Inscriptum documents.
- Export documents to HTML.
- Install via npm, Cargo, or platform installers.
