# Unreleased

### Bug fixes
- [agent] A finding fixed only in the pull request's description (for example a lint suppression or a test-first exception it must name) is accepted as FIXED without an empty commit; the verifiers check the new description.
