#!/bin/sh
set -eu

if [ "$#" -ne 2 ]; then
    echo "Usage: sh tests/integration/nats_credentials.sh <nsc> <article-delivery>" >&2
    exit 2
fi
nsc=$1
article_delivery=$2
broker_image=nats:2.12.15-alpine@sha256:b270f5e2428354c0335612694d7dd2fb588148e567a5757fdff325ef9c9332e6
umask 077
work=$(mktemp -d)
broker=
cleanup() {
    if [ -n "$broker" ]; then
        docker --host unix:///var/run/docker.sock rm -f "$broker" >/dev/null
    fi
    rm -f "$work/broker/server.conf" "$work/broker/tls.conf" "$work/broker/tls.crt" "$work/broker/tls.key" \
        "$work/tls.csr" "$work/tls.ext" "$work/ca.key" "$work/ca.crt" "$work/user.creds"
    # nsc generates only synthetic operator/account/user credentials under this named directory.
    rm -r "$work/nsc"
    rmdir "$work/broker"
    rmdir "$work"
}
trap cleanup EXIT

mkdir "$work/nsc" "$work/broker"
"$nsc" -H "$work/nsc" add operator --name credentials-proof --sys >/dev/null
"$nsc" -H "$work/nsc" add account --name delivery >/dev/null
# The four Article Delivery streams reserve 52 MiB in total.
"$nsc" -H "$work/nsc" edit account --name delivery --js-disk-storage 64MiB >/dev/null
"$nsc" -H "$work/nsc" add user --account delivery --name provisioner >/dev/null
"$nsc" -H "$work/nsc" generate creds --account delivery --name provisioner --output-file "$work/user.creds" >/dev/null
"$nsc" -H "$work/nsc" generate config --mem-resolver >"$work/broker/server.conf"
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj '/CN=ERP4US test CA' \
    -addext 'basicConstraints=critical,CA:TRUE' -keyout "$work/ca.key" -out "$work/ca.crt" 2>/dev/null
openssl req -new -newkey rsa:2048 -nodes -subj '/CN=localhost' \
    -keyout "$work/broker/tls.key" -out "$work/tls.csr" 2>/dev/null
printf '%s\n' 'subjectAltName=DNS:localhost' 'extendedKeyUsage=serverAuth' >"$work/tls.ext"
openssl x509 -req -in "$work/tls.csr" -CA "$work/ca.crt" -CAkey "$work/ca.key" \
    -set_serial 1 -days 1 -extfile "$work/tls.ext" -out "$work/broker/tls.crt" 2>/dev/null
cat >"$work/broker/tls.conf" <<'EOF'
include server.conf
jetstream { store_dir: "/tmp/erp4us-credentials-proof" }
tls { cert_file: "/fixture/tls.crt", key_file: "/fixture/tls.key" }
EOF
broker=$(docker --host unix:///var/run/docker.sock run -d --rm -p 127.0.0.1::4222 \
    --user "$(id -u):$(id -g)" -v "$work/broker:/fixture:ro" \
    "$broker_image" -c /fixture/tls.conf)
address=$(docker --host unix:///var/run/docker.sock port "$broker" 4222/tcp)
if ! NATS_URL="tls://localhost:${address##*:}" NATS_CREDENTIALS_FILE="$work/user.creds" \
    NATS_CA_FILE="$work/ca.crt" timeout 30 "$article_delivery" init; then
    docker --host unix:///var/run/docker.sock logs --tail 30 "$broker" >&2
    exit 1
fi
echo "Article Delivery provisioned JetStream over TLS using a generated NATS credentials file"
