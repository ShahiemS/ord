# Publishing Ord

1. Push the changes to master. Leave the Cargo version and Git tags alone.
2. Open **Actions → Publish ORD Release → Run workflow** on master.
3. Choose **patch**, **minor** or **major**. Check **Test Linux x86_64 only without publishing** for a trial run. Leave it unchecked to publish all four targets.

Ord increments the highest stable version in Cargo.toml or the Git tags. Tags with a leading v count too. The trial runs the Linux tests, restarts on a restored disposable database and verifies a signed manifest. It leaves the repository and releases unchanged.

A real release tests Linux musl and macOS on Intel and ARM. The final job checks the binaries, signs their manifests using the repository secret ORD_RELEASE_PRIVATE_KEY and verifies them against release-public.pem. Set the repository variable ORD_RELEASE_FROM to a tested SemVer source range. Keep the signing key in GitHub Secrets.

The job pushes the version commit and its tag together. It uploads twelve files to a draft, downloads them and compares their contents before publishing. If master changes during the build, start a new run on the latest master. If a failure occurs after tagging, check for a draft and fix the error. A new run reserves a higher version. Do not publish an incomplete draft.

## Site updates

Publishing does not install a release. On each site, check for updates, check your independent backup and confirm installation in the dashboard. The updater validates the three files for the running platform and checks the declared compatibility of each installed theme and plugin. Test custom extensions before changing their ord_version ranges. Releases never rewrite these ranges on a site.
