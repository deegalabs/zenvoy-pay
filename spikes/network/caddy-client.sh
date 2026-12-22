#!/bin/sh
# Handshakes against the Caddy container; $1 is its root certificate. "ClientHello sent" counts the ones the client sent
# (2 means that Caddy asked for another key share).
t() {
  echo "\$ openssl s_client -connect caddy.test:443 $*"
  o=$(timeout 10 openssl s_client -connect caddy.test:443 -servername caddy.test -verify_hostname caddy.test \
    -CAfile "$root" -verify_return_error "$@" -msg </dev/null 2>&1)
  echo "$o" | grep -aE '^New, |^Negotiated TLS1.3 group|^Peer Temp Key|^Verification|alert (handshake|illegal)' | cut -c1-160 | sort -u
  echo "ClientHello sent: $(echo "$o" | grep -ac '>>>.*ClientHello')"
}
root=$1
t -groups X25519MLKEM768:X25519
t -groups '*X25519:*X25519MLKEM768'
t -groups '*X25519:X25519MLKEM768'
t -groups X25519MLKEM768
t -groups X25519:secp256r1
for g in X25519 secp256r1 secp384r1 secp521r1 X448; do t -groups $g; done
t -tls1_2
t -quic -alpn h3 -groups X25519MLKEM768
t -quic -alpn h3 -groups '*X25519MLKEM768:X25519'
t -quic -alpn h3 -groups X25519
