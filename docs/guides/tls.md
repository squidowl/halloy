# TLS Compatibility and Troubleshooting

Halloy uses the AWS-LC provider for TLS. It supports TLS 1.2
and TLS 1.3 with the [rustls AWS-LC cipher suite defaults](https://docs.rs/rustls/0.23.48/rustls/crypto/aws_lc_rs/static.DEFAULT_CIPHER_SUITES.html).

TLS 1.3 prefers `X25519MLKEM768`, which combines X25519 with the post-quantum
ML-KEM-768 algorithm for key establishment. The added protection applies when
the connection negotiates the hybrid group. Classical P-384, X25519, and P-256
remain available for compatibility. TLS 1.2 uses classical key exchange.

Certificate authentication is a separate step, and servers can continue using
RSA or ECDSA certificates. TLS protects the connection between Halloy and the IRC
server. The server can read your messages, so hybrid TLS does not provide
end-to-end IRC encryption.

## Troubleshooting a TLS handshake

The error `received fatal alert: HandshakeFailure` indicates a TLS handshake
could not be completed with the server. For a successful handshake, the server
*must* support TLS 1.2 or TLS 1.3, and it *must* have a cipher suite, signature
algorithm, and key exchange group in common with Halloy.

::: tip
[`dangerously_accept_invalid_certs`](/configuration/servers#dangerously_accept_invalid_certs)
skips certificate chain, hostname, and handshake signature verification. The
connection still requires compatible TLS parameters.
:::

### Halloy logs

Halloy records the negotiated TLS version, cipher suite, and key exchange group at
DEBUG level. Set the thresholds in [logs configuration](/configuration/logs) to
see the record in the file and Logs pane.

```toml
[logs]
file_level = "debug"
pane_level = "debug"
```

The file threshold defaults to `debug`. Restart Halloy after changing it and
reconnect to see a new handshake record. The record describes client-side TLS
completion. Client authentication at the server or IRC registration can still
fail afterward.

### [OpenSSL](https://openssl-library.org/)

You can test a server's TLS 1.3 handshake with OpenSSL with the command:

```sh
echo | openssl s_client -connect HOST:PORT -tls1_3 -brief
```

where `HOST` and `PORT` should be replaced with the address and port used in
your Halloy server configuration.

Or test a TLS 1.2 handshake with:

```sh
echo | openssl s_client -connect HOST:PORT -tls1_2 -brief
```

::: tip
If connecting to a server where `HOST` is (or can be) a name, rather than an IP
address, then adding `-servername HOST` after `HOST:PORT` may be necessary. This
option sets the TLS Server Name Indication, informing the server which hostname
the client is attempting to connect to.
:::

### [Nmap](https://nmap.org/)

A successful OpenSSL handshake only shows the single cipher suite negotiated by
that connection. Nmap is an alternative that can be used to enumerate the cipher
suites accepted by a server.  Using the command:

```sh
nmap -Pn --script ssl-enum-ciphers -p PORT HOST
```

Nmap will attempt to enumerate all cipher suites that the server accepts by
repeatedly initiating SSLv3/TLS connections.

## Connections protected by another transport

Halloy does not allow its accepted cipher suites to be configured. However, if
the entire connection is carried through a trusted encrypted transport, such as
a carefully configured VPN, then TLS can be disabled with `use_tls = false`
(sending the IRC connection as plaintext). It is recommended to use TLS whenever
possible, and only disable it if you understand the associated risks.
