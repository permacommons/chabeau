# Verifying Downloads

## If macOS blocks the file

The files are not signed by Apple, so macOS may refuse to open them. If you trust the download,
allow it with:

```bash
xattr -d com.apple.quarantine ./chabeau
```

## Checking that a file is genuine

Every release and nightly build includes `SHA256SUMS`, which lists the checksums of all files. It
is signed on GitHub with [Sigstore](https://www.sigstore.dev/), so you can check that it was made
by our release process.

1. Download the file for your system, `SHA256SUMS`, `SHA256SUMS.sig` and `SHA256SUMS.pem` into the
   same folder.
2. Check the signature with [cosign](https://docs.sigstore.dev/cosign/system_config/installation/).
   For the `Nightly` build, replace `publish` with `nightly` in this command:

   ```bash
   cosign verify-blob \
     --signature SHA256SUMS.sig \
     --certificate SHA256SUMS.pem \
     --certificate-identity 'https://github.com/permacommons/chabeau/.github/workflows/publish.yml@refs/heads/main' \
     --certificate-oidc-issuer https://token.actions.githubusercontent.com \
     SHA256SUMS
   ```

3. Check the file itself:

   ```bash
   sha256sum --ignore-missing -c SHA256SUMS         # Linux
   shasum -a 256 --ignore-missing -c SHA256SUMS     # macOS
   ```
