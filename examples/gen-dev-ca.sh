#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "$0")" && pwd)/certs"
mkdir -p "$DIR"

openssl req -x509 -newkey rsa:4096 \
  -keyout "$DIR/ca.key" \
  -out    "$DIR/ca.crt" \
  -days 3650 -nodes \
  -subj "/CN=enclo-proxy dev CA"

chmod 600 "$DIR/ca.key"

echo ""
echo "Generated:"
echo "  $DIR/ca.crt"
echo "  $DIR/ca.key"
echo ""
echo "To install on Fedora:"
echo "  sudo cp $DIR/ca.crt /etc/pki/ca-trust/source/anchors/enclo-proxy.crt"
echo "  sudo update-ca-trust"
