# Working on Rino

## Tag every version you install

**Whenever you install a new package of Rino, its version must be a Git tag, pushed to GitHub.**

The version comes from the number of commits, so commit first, then install, then tag:

```sh
scripts/update.sh   # builds, installs and restarts Rino
v=v$(plutil -extract CFBundleShortVersionString raw /Applications/Rino.app/Contents/Info.plist)
git tag -a "$v" -m "<what is new>" && git push origin "$v"
git ls-remote --tags origin "$v"   # must print the tag
```

Tag the commit that was installed, and never move a tag that exists.
