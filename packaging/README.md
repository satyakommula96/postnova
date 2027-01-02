# Packages

| Script | Makes |
| --- | --- |
| `deb.sh` (`just deb`) | The Debian package |
| `rpm.sh` (`just rpm`) | The RPM package |
| `just appimage` | The AppImage |
| `apt-repo.sh` | A signed apt repository out of `.deb` files |

Pushing a version tag builds them all for x86-64 and 64-bit Arm
(`.github/workflows/release.yml`). Running that workflow by hand builds the
same files as artifacts and publishes nothing.

## The apt repository

With it, `apt upgrade` brings new versions of Postnova. Each release puts its
packages there, signed, on this repository's GitHub Pages. Until the steps
below are done the release skips it, and everything else works as before.

They are done once, by the maintainer. The key is what users' computers
trust: make it on your own computer, and keep a copy offline. If it is lost,
every user has to fetch a new one by hand.

1. Make a key only for this, without a passphrase, as the workflow cannot
   type one:

   ```sh
   export GNUPGHOME=$(mktemp -d)
   gpg --batch --passphrase '' --quick-generate-key "Postnova packages" ed25519 sign never
   gpg --armor --export-secret-keys > postnova-signing-key.asc
   ```

2. Keep `postnova-signing-key.asc` somewhere safe that is not this
   repository, and give it to the workflow:

   ```sh
   gh secret set APT_SIGNING_KEY < postnova-signing-key.asc
   ```

3. In the repository's Settings → Pages, set the source to *GitHub Actions*.
4. In Settings → Environments → `github-pages`, allow deployments from tags
   named `v*`: by default only `main` may deploy.

The next release publishes the repository. Its front page,
<https://satyakommula96.github.io/postnova/>, has the commands that add it.
Once it is there, add them to the README and the website.

Versions with a `-`, such as `0.7.0-rc.1`, are not put there, so nobody is
upgraded to one by apt.
