# Publishing Ord

1. Push the changes to master. Leave the Cargo version and Git tags alone.
2. Open **Actions → Publish ORD Release → Run workflow** on master.
3. Choose **patch**, **minor** or **major** and select a release profile.
4. Check **Test the selected platforms without publishing** for a trial run. Leave it unchecked to publish.

| Profile | Platforms | Files |
| --- | --- | --- |
| **fast** (default) | Linux x86_64 musl | 3 |
| **full** | Linux musl and macOS on Intel and ARM | 12 |

Fast skips both Mac runners and Linux ARM. Use Full for users on those platforms. Each publication uses a new version, including a Full release following a Fast one.

Ord increments the highest stable version in Cargo.toml or the Git tags. Tags with a leading v count too. Both profiles test the selected binaries and restart Linux x86_64 on a restored disposable database. Trial runs verify signatures and leave the repository and releases unchanged.

GitHub saves compiled Rust dependencies after the first successful build of each platform. Builds reuse them across both profiles and version bumps. The runner, target, Rust version and dependency lock data determine the cache key. Ord itself builds from source on every run.

The final job checks the binaries, signs their manifests using the repository secret ORD_RELEASE_PRIVATE_KEY and verifies them against release-public.pem. Set the repository variable ORD_RELEASE_FROM to a tested SemVer source range. Keep the signing key in GitHub Secrets.

The job pushes the version commit and its tag together. It uploads the selected files to a draft, downloads them and compares their contents before publishing. If master changes during the build, start a new run on the latest master. If a failure occurs after tagging, check for a draft and fix the error. A new run reserves a higher version. Do not publish an incomplete draft.

## Site updates

Publishing does not install a release. On each site, check for updates, check your independent backup and confirm installation in the dashboard. The updater validates the three files for the running platform and checks the declared compatibility of each installed theme and plugin. Test custom extensions before changing their ord_version ranges. Releases never rewrite these ranges on a site.
