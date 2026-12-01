#!/bin/sh
set -eu

# 此 overlay 只用于启用版。使用网关相同的开启值，避免在容器网络内以明文启动。
enabled=${PERI_SWARM_VAULTS_ENABLED:-}
enabled=${enabled#"${enabled%%[![:space:]]*}"}
enabled=${enabled%"${enabled##*[![:space:]]}"}
case "$enabled" in
    1|[Tt][Rr][Uu][Ee]|[Yy][Ee][Ss]|[Oo][Nn]) ;;
    *) echo 'Vaults overlay requires PERI_SWARM_VAULTS_ENABLED to be enabled' >&2; exit 1 ;;
esac

# nginx 校验专用 CA 和主机名。叶证书只允许单一 DNS SAN，以排除 CN 回退。
if ! san=$(openssl x509 -in "${PERI_SWARM_VAULT_TLS_CERT_FILE:-}" -noout -ext subjectAltName 2>/dev/null) ||
    ! printf '%s\n' "$san" | awk '
        NR == 1 && /^X509v3 Subject Alternative Name:( critical)?[[:blank:]]*$/ { header = 1 }
        NR == 2 && /^[[:blank:]]*DNS:peri-swarm[[:blank:]]*$/ { dns = 1 }
        END { exit !(NR == 2 && header && dns) }
    '; then
    echo 'Vault gateway certificate requires the DNS SAN peri-swarm' >&2
    exit 1
fi

exec /usr/local/bin/peri-swarm-entrypoint.sh
