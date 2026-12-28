# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Security

- At most 1,000 phones can be registered, and 50 a day from one network, so strangers cannot fill the disk. Phones that never paired still make room after a day.
- A phone can sync at most 60 times a minute.

## [0.1.0] - 2026-12-27

### Added

- Pairing of two phones with a six-character code that works for ten minutes.
- Sync of each person's day and of one shared garden.
- Pokes, at most one per person every 30 minutes, with an optional push through Firebase.
- Leaving, which deletes everything the couple shared on the server.
