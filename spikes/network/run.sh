#!/usr/bin/env bash
# Runs every probe and writes the raw output to output/. Needs docker and cargo. Starts one Caddy container and one
# docker network, and removes both. It contacts only the public testnet endpoints named below, and sends no transaction.
set -euo pipefail
cd "$(dirname "$0")"
source ../../deploy/images.env
lwd=(testnet.zec.rocks:443 testnet.lwd.zfnd.org:443)
bsc=(bsc-testnet-rpc.publicnode.com:443 bsc-testnet-dataseed.bnbchain.org:443 bsc-testnet.bnbchain.org:443
  bsc-prebsc-dataseed.bnbchain.org:443 data-seed-prebsc-{1,2}-s{1,2,3}.bnbchain.org:8545 bsc-rpc-public.chainpulse.cc:443)
docker build -q -t zenvoy-net-spike . >/dev/null
client=(docker run --rm -v "$PWD:/s:ro")
stamp() { echo "# $(date -u +%FT%TZ)"; "${client[@]}" zenvoy-net-spike openssl version | sed 's/^/# /'; }

{ stamp; "${client[@]}" zenvoy-net-spike python3 -I /s/lightwalletd.py "${lwd[@]}"; } >output/lightwalletd.txt
{ stamp; "${client[@]}" zenvoy-net-spike python3 -I /s/lightwalletd.py --node "${lwd[@]}"; } >output/lightwalletd-node.txt
{ stamp; "${client[@]}" zenvoy-net-spike sh /s/tls.sh "${lwd[@]}" "${bsc[@]}"; } >output/tls-openssl.txt
{
  stamp
  for e in lightwalletd.testnet.cipherscan.app:443 lightwalletd.testnet.electriccoin.co:9067 testnet.lightwalletd.com:9067; do
    echo "\$ curl https://$e"
    "${client[@]}" zenvoy-net-spike curl -sS -o /dev/null --http2 --connect-timeout 20 -m 30 -w 'HTTP %{http_code}\n' "https://$e" 2>&1 || true
  done
} >output/not-usable.txt
{
  echo "# $(date -u +%FT%TZ)"
  curl --version | head -1 | sed 's/^/# /'
  for e in "${bsc[@]}"; do
    path=; [ "${e%:*}" = bsc-rpc-public.chainpulse.cc ] && path=/testnet
    echo "\$ curl https://$e$path eth_chainId"
    curl -s -m 20 -w ' HTTP %{http_code}\n' -H 'content-type: application/json' \
      -d '{"jsonrpc":"2.0","id":1,"method":"eth_chainId","params":[]}' "https://$e$path" | tr -d '\r' | tail -c 200 || true
  done
} >output/bsc-chain-id.txt
{
  echo "# $(date -u +%FT%TZ)"
  for f in "" "--features tls12"; do
    echo "\$ cargo run --locked $f"
    # shellcheck disable=SC2086
    (cd rustls-probe && cargo run -q --locked $f -- "${lwd[@]}" "${bsc[@]}")
  done
} >output/tls-rustls.txt

tmp=$(mktemp -d)
trap 'docker rm -f zenvoy-spike-caddy >/dev/null 2>&1 || true; docker network rm zenvoy-spike >/dev/null 2>&1 || true; rm -rf "$tmp"' EXIT
docker network create zenvoy-spike >/dev/null
{
  stamp
  echo "# $CADDY_IMAGE"
  for curves in "" "curves x25519mlkem768 x25519 secp256r1" "curves x25519"; do
    printf '{\n\tskip_install_trust\n}\nhttps://caddy.test {\n\ttls internal {\n\t\t%s\n\t}\n\trespond "ok"\n}\n' "$curves" >"$tmp/Caddyfile"
    docker run -d --name zenvoy-spike-caddy --network zenvoy-spike --network-alias caddy.test \
      -v "$tmp/Caddyfile:/etc/caddy/Caddyfile:ro" "$CADDY_IMAGE" >/dev/null
    sleep 4
    docker exec zenvoy-spike-caddy cat /data/caddy/pki/authorities/local/root.crt >"$tmp/root.crt"
    echo "## tls internal { $curves }"
    docker run --rm --network zenvoy-spike -v "$PWD:/s:ro" -v "$tmp/root.crt:/root.crt:ro" zenvoy-net-spike sh /s/caddy-client.sh /root.crt
    docker rm -f zenvoy-spike-caddy >/dev/null
  done
} >output/caddy.txt
