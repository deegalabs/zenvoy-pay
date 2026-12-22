#!/bin/sh
# For each host:port, the TLS version and group with the hybrid group offered first, without it, with X25519 only,
# and with TLS 1.3 only. The certificate and the host name are checked in every handshake.
for e in "$@"; do
  h=${e%:*}
  for o in "-groups X25519MLKEM768:X25519:secp256r1" "-groups X25519:secp256r1" "-groups X25519" "-tls1_3"; do
    echo "\$ openssl s_client -connect $e -servername $h -verify_hostname $h -verify_return_error $o"
    timeout 20 openssl s_client -connect "$e" -servername "$h" -verify_hostname "$h" -verify_return_error $o </dev/null 2>&1 |
      grep -aE '^New, |^Negotiated TLS1.3 group|^Peer Temp Key|^Verif|alert|errno|error:' | cut -c1-160 | sort -u
  done
done
