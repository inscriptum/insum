# Releasing

Update the workspace version, dependency version, lockfile and changelog.
Run the checks and merge the approved changes into the release branch. Push a
matching version tag to start the release workflow:

```sh
git tag 0.1.0
git push origin 0.1.0
```

The workflow builds platform archives and installers, creates a GitHub Release,
and publishes the packages. Check the workflow result before announcing the
release.

If publication fails, fix the cause and rerun the workflow for the same tag.
Existing artifacts and registry packages must match the rebuilt content; if a
rebuild differs, use a new version instead of replacing published content.
