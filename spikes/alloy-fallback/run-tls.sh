#!/usr/bin/env bash
# Spike #102. Needs cargo, openssl and python3. Writes output/tls.txt. Sends only eth_chainId, to two public testnet
# endpoints and to a local server.
set -euo pipefail
cd "$(dirname "$0")"
bin=${CARGO_TARGET_DIR:-target}/release/tls
cargo build -q --release --locked --bin tls
tmp=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null || true; rm -rf "$tmp"' EXIT
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj "/CN=spike ca" \
  -keyout "$tmp/ca.key" -out "$tmp/ca.pem" 2>/dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=localhost" -keyout "$tmp/leaf.key" -out "$tmp/leaf.csr" 2>/dev/null
printf 'subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n' >"$tmp/ext"
openssl x509 -req -in "$tmp/leaf.csr" -CA "$tmp/ca.pem" -CAkey "$tmp/ca.key" -CAcreateserial -days 2 -extfile "$tmp/ext" -out "$tmp/leaf.pem" 2>/dev/null
mkdir "$tmp/dir" && cp "$tmp/ca.pem" "$tmp/dir/$(openssl x509 -hash -noout -in "$tmp/ca.pem").0"
python3 -I proxy.py >>"$tmp/proxy.log" & pids=$!
python3 -I rpc_server.py "$tmp/leaf.pem" "$tmp/leaf.key" >>"$tmp/proxy.log" & pids+=" $!"
sleep 1
for pid in $pids; do kill -0 "$pid"; done # both must have found their ports free
public=https://bsc-testnet-rpc.publicnode.com
t() { # [VAR=value] args of tls
  local e=(); while [[ $1 == *=* && $1 != http* ]]; do e+=("$1"); shift; done
  echo "\$ ${e[*]/$tmp\//}${e:+ }tls ${*/$tmp\//}"
  : >"$tmp/proxy.log"
  env "${e[@]}" timeout 40 "$bin" "$@" 2>&1 | grep -oE 'chain id [0-9]+|UnknownIssuer|tls handshake eof|BadScheme|HttpError \{ status: [0-9]+|ERR.*' | sort -u | head -3 || true
  sed 's/^/  /' "$tmp/proxy.log" | sort -u
}
{
  echo "# $(date -u +%FT%TZ)"
  cargo tree --locked -e normal --prefix none | grep -E '^(alloy|reqwest|rustls|rustls-platform-verifier|rustls-native-certs|webpki-roots) v' | sed 's/ (\*)//; s/^/# /' | sort -u
  echo "## which provider"
  for url in $public https://bsc-testnet-dataseed.bnbchain.org; do
    for p in none product x25519; do t HTTPS_PROXY=http://127.0.0.1:18999 $p $url; done
  done
  echo "## which roots"
  t product $public
  t SSL_CERT_FILE="$tmp/ca.pem" product $public
  t product https://localhost:18998
  t SSL_CERT_FILE="$tmp/ca.pem" product https://localhost:18998
  t SSL_CERT_DIR="$tmp/dir" product https://localhost:18998
  echo "## roots supplied by the caller"
  t product $public webpki
  t SSL_CERT_FILE="$tmp/ca.pem" product $public webpki
  t SSL_CERT_FILE="$tmp/ca.pem" product https://localhost:18998 webpki
  t SSL_CERT_FILE="$tmp/ca.pem" product $public empty-roots
  echo "## plain http, redirects and proxies, with the local CA as the only root"
  local=https://localhost:18998 plain=http://127.0.0.1:18997 proxy=http://127.0.0.1:18999
  for strict in "" strict; do
    t product $local "$tmp/ca.pem" $strict
    t product $plain "$tmp/ca.pem" $strict
    t product $local/redirect "$tmp/ca.pem" $strict
    t HTTPS_PROXY=$proxy product $local "$tmp/ca.pem" $strict
    t ALL_PROXY=$proxy product $local "$tmp/ca.pem" $strict
  done
  echo "## strict client, public endpoint"
  t product $public webpki strict
} >output/tls.txt
