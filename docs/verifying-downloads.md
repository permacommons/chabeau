# Verifying Downloads

Each nightly artifact includes per-file SHA-256 checksums plus a combined
`SHA256SUMS` file. Nightly releases also include `SHA256SUMS.sig` and
`SHA256SUMS.pem`, produced by keyless Sigstore signing in GitHub Actions.

On macOS, unsigned nightly binaries may be quarantined by Gatekeeper. If you
trust the downloaded artifact, you can remove the quarantine attribute:

```bash
xattr -d com.apple.quarantine ./chabeau
```

Run unsigned binaries at your own risk.

Stable release artifacts are signed by `.github/workflows/publish.yml`.
Nightly checksum manifests are signed by `.github/workflows/nightly.yml`.
You can verify them with:

```bash
# Stable release checksums
cosign verify-blob \
  --signature SHA256SUMS.sig \
  --certificate SHA256SUMS.pem \
  --certificate-identity-regexp 'https://github.com/permacommons/chabeau/\.github/workflows/publish\.yml@refs/heads/main' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  SHA256SUMS

# Nightly checksums
cosign verify-blob \
  --signature SHA256SUMS.sig \
  --certificate SHA256SUMS.pem \
  --certificate-identity-regexp 'https://github.com/permacommons/chabeau/\.github/workflows/nightly\.yml@refs/heads/main' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  SHA256SUMS

sha256sum -c SHA256SUMS
```
