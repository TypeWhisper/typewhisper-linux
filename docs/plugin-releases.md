# Publishing a plugin

A plugin release is one plugin at one version: a GitHub release
`plugin-<slug>-v<version>` with a ZIP of the plugin for x86_64 and one for
aarch64, and the plugin's entry in `plugins-v1.json` on the `gh-pages` branch,
which GitHub Pages serves at
`https://typewhisper.github.io/typewhisper-linux/plugins-v1.json`. The slug is
the plugin's folder under `plugins/`, such as `groq` or `whisper-cpp`. The feed
format is in [plugin-catalog.md](plugin-catalog.md).

The workflow `.github/workflows/plugin-release.yml` does all of it. Nobody
uploads files or edits the feed by hand.

## Steps

1. Raise `version` in `plugins/<slug>/manifest.json`, and `minHostVersion` if
   the plugin needs a newer app. Merge that into `main`.
2. Optional dry run: Actions › Plugin release › Run workflow, pick the plugin
   and leave "Build, pack and check the feed, but publish nothing" on. The
   run builds and tests everything; its summary shows the new feed entry, and
   its artifacts hold the ZIPs and the feed.
3. Tag the merged commit and push the tag:

   ```sh
   git tag plugin-groq-v0.2.0 <commit on main>
   git push origin plugin-groq-v0.2.0
   ```

   Or run the workflow by hand on `main` with the dry run switched off; it then
   creates the tag on the commit it built.
4. Approve the run when GitHub asks for the `release` environment.

The same tag starts the workflow Package repositories, which publishes the
plugin's `.deb` and `.rpm` to packages.typewhisper.com; approve that run too.
A release by hand creates its tag with the workflow token, which starts no
workflow, so its publish job starts Package repositories on the tag.
[native-packages.md](native-packages.md#publishing) describes it.

With a tag, approve Package repositories first, and Plugin release only after
that run's publish job succeeded. Once the plugin is released, the feed's
`package` object tells the app to install it from the repository. A release by
hand pushes the feed before it starts Package repositories, so until that run
has published, the feed names a package that the repository does not have yet.
Release a plugin's first native package with a tag.

## What the workflow does

| Job | Does |
| --- | --- |
| Name the release | Reads the plugin from the tag or the input. A tag whose version differs from the manifest stops here. Publishing by hand only works on `main`. |
| Build | For x86_64 and aarch64 in the GNOME 51 SDK container of CI: builds the app and the plugin's Flatpak add-on, packs the add-on's plugin folder as a ZIP, unpacks it in the bare GNOME runtime and checks that the plugin answers `initialize` (each Whisper CPU build as well). |
| Feed | Takes `plugins-v1.json` from `gh-pages`, puts in the plugin's entry with the size and SHA-256 of each ZIP, and checks the result. Runs in the dry run too. |
| Publish | Only for a tag or a run by hand without dry run, in the environment `release`. Stops unless the environment has a required reviewer. Writes and checks the feed again against `gh-pages` as it is then, creates the release (or replaces its files on a rerun), downloads every ZIP from the release and compares it with the feed, then pushes the feed to `gh-pages`. |

The feed check is `cargo run -p tw-plugin-catalog --example check_feed -- <new> <published>`.
It refuses the feed when the app would refuse it or drop any entry, when a
published plugin is missing, when a version goes down, and when a published
version changes in place. So a version can be released once; for new files,
raise the version. Only its `package` and Flathub add-on (`flatpak.extension`)
may be added later, since they can come after the release. A failed run publishes nothing, or, if it stopped after the
release, publishes the feed when it runs again.

## Where the entry comes from

| Field | Source |
| --- | --- |
| `id`, `name`, `version`, `minHostVersion`, `protocolVersion`, `categories`, `locality` | `plugins/<slug>/manifest.json` |
| `supportedArchitectures` | `architectures` of the manifest; each needs its ZIP |
| `description`, `author` | `<summary>` and the developer name of the add-on's AppStream template `packaging/flatpak/<add-on>.metainfo.xml.in` |
| `descriptions` | The translations of that summary in `po/`, keyed `de`, `es`, `ja`, `zh-Hans` |
| `detailsURL`, `iconURL` | `packaging/plugin-catalog.json` |
| `flatpak.runtime` | Runtime and branch of the app manifest, `org.gnome.Platform//51` |
| `flatpak.downloads` | The ZIPs of this run |
| `flatpak.extension` | The add-on, only when `addonPublished` is `true` in `packaging/plugin-catalog.json` |
| `package` | Copied from `packaging/plugin-catalog.json` when present |

`packaging/plugin-catalog.json` has an object per slug:

| Key | Meaning |
| --- | --- |
| `addon` | The plugin's Flatpak add-on; the workflow builds `packaging/flatpak/<addon>.json`. Required. |
| `packageName` | The name of the plugin's `.deb` and `.rpm` package, `typewhisper-plugin-<name>`; see [native-packages.md](native-packages.md). Required. |
| `detailsURL`, `iconURL` | Optional `https://` addresses for the feed. |
| `addonPublished` | `true` once users can install the add-on from Flathub or another remote; then Flatpak builds without downloads offer it. Default `false`. |
| `package` | The feed's `package` object, such as `{"name": "typewhisper-plugin-groq", "formats": ["deb", "rpm"]}`, once TypeWhisper's package repositories carry the plugin. Its `name` must be `packageName`. |

A new plugin needs its folder under `plugins/`, its add-on manifest and
AppStream template in `packaging/flatpak/`, an entry in
`packaging/plugin-catalog.json`, and its slug in the workflow's list of plugins.

## The ZIP

`<id>-<version>-flatpak-gnome51-<x64|arm64>.zip` holds the files of the add-on's
`/app/plugins/<Name>/<id>/` folder at its top, `manifest.json` among them, and
the add-on's license notices under `licenses/`. It has only regular files, no
directories, links or paths outside the folder; executables have mode 755,
everything else 644. The entries carry a fixed date, so the same files give the
same ZIP.

## Tools

`tools/catalog/plugin_release.py` has the steps as commands; `--help` lists
them. With an add-on built by flatpak-builder in `build-dir-groq`:

```sh
tools/catalog/plugin_release.py pack groq build-dir-groq zips
tools/catalog/test-plugin-zip.sh zips/com.typewhisper.groq-0.1.0-flatpak-gnome51-arm64.zip
```

The second command needs flatpak with the GNOME 51 runtime. CI packs and tests
every plugin this way in its Flatpak job, and runs
`tools/catalog/test_plugin_release.py` with `check_feed` against the test feed.

## Before the first release

These settings belong to the repository and only an admin can make them.

1. **Environment `release`.** Settings › Environments › New environment,
   name `release`:
   - Required reviewers: the maintainer. Without one the publish job stops at
     its first step and publishes nothing. GitHub creates `release` without any
     protection when a run first names it, which is why the job checks.
   - Deployment branches and tags: "Selected branches and tags", with the
     branch `main` and the tag patterns `plugin-*` and `v*` (the app's tag,
     for the package repositories).
   - Optionally switch off "Allow administrators to bypass configured
     protection rules".
2. **Workflow permissions.** Nothing to change. The publish job asks for
   `contents: write` itself, which GitHub grants with the repository default
   "Read repository contents and packages permissions".
3. **GitHub Pages**, after the first release has created `gh-pages`: Settings ›
   Pages › Build and deployment › Source "Deploy from a branch", branch
   `gh-pages`, folder `/ (root)`. Then check that the feed address above serves
   the file. Each later release updates it with its push.
