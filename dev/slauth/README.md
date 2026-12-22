# The local slauth client key

`parcel-client-key.pem` is the private key a local Parcel signs its code
exchange with at a local slauth (`AUTH_SLAUTH_CLIENT_KEY`; `prox.yaml` sets
it). **It is public by design**: it proves nothing about who holds it, so slauth
registers it for the `local` environment only, and Parcel refuses to start with
it under `APP_ENV=production`. Never register it for staging or production.

Its public JWK, for the `parcel` client's `jwks.local` in slauth's
`oauth_clients.json`:

```json
{"kty":"OKP","crv":"Ed25519","x":"0K4twcyflXiqtC97dTc74LJ0vBHI6v7f7W8QFHHVY3U","kid":"6j887ls5AY8Kc2y344UQuxC7x-dJjhjxObRZIRbqNqg","alg":"EdDSA","use":"sig"}
```

Made with slauth's `scripts/admin-cli.sh client-key new --alg ed25519`; the
`kid` is the key's RFC 7638 thumbprint, which Parcel logs at boot. A deployed
environment's key: [deploy/README.md](../../deploy/README.md), "The slauth
client key".
