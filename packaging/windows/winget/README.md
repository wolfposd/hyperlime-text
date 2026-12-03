# winget manifests

Templates for submitting Hyperlime to
[winget-pkgs](https://github.com/microsoft/winget-pkgs). For a release,
replace `@VERSION@` and `@SHA256@` (the `.msi`'s SHA-256, listed in the
release's `SHA256SUMS.txt`) and open a pull request there with the three files
under `manifests/h/Hyperlime/Hyperlime/<version>/`, or let
[`wingetcreate update`](https://github.com/microsoft/winget-create) do it:

    wingetcreate update Hyperlime.Hyperlime --version VERSION --urls MSI_URL --submit

The package identifier `Hyperlime.Hyperlime` must stay the same across
releases.
