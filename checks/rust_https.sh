#!/usr/bin/env bash
# Isolated TLS check. No service changes, ACME requests or public listeners.
set -euo pipefail
work=$(mktemp -d)
pid=
cleanup(){
    if [[ -n $pid ]]; then kill -QUIT "$pid" 2>/dev/null || :; wait "$pid" || :; fi
    rm -rf -- "$work"
}
trap cleanup EXIT
# shellcheck disable=SC1090
source <(sed -n '/^# BEGIN native HTTPS helpers/,/^# END native HTTPS helpers/p' install.sh)
export source=localhost challenge=$work/acme port=34268 owner='# YadrenoVPN test'
chmod 755 "$work"
install -d -m755 "$challenge/.well-known/acme-challenge"
declare -a listeners probes
export ipv4='*' ipv6='*'
prepare_listeners
[[ $(listen_lines 80) == $'    listen 0.0.0.0:80;\n    listen [::]:80;' ]]
ipv4=-
ipv6=-
if prepare_listeners 2>/dev/null; then exit 1; fi
ipv4=127.0.0.1
prepare_listeners
[[ $(listen_lines 80) == '    listen 127.0.0.1:80;' ]]
if local_ip 4 '127.0.0.1;invalid' || local_ip 6 '2001:db8::dead'; then exit 1; fi
if grep -q '00000000000000000000000000000001 ' /proc/net/if_inet6; then
    ipv4=-
    ipv6=::1
    prepare_listeners
    [[ $(listen_lines 80) == '    listen [::1]:80;' ]]
    ipv4=127.0.0.1
    prepare_listeners
    [[ ${#listeners[@]} == 2 && ${#probes[@]} == 2 ]]
fi
source=test.invalid
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=test.invalid -addext "subjectAltName=DNS:test.invalid" -keyout "$work/key" -out "$work/cert" 2>/dev/null
openssl genrsa -out "$work/other" 2048 2>/dev/null
check_certificate "$source" "$work/cert" "$work/key"
if check_certificate wrong.invalid "$work/cert" "$work/key" || check_certificate "$source" "$work/cert" "$work/other"; then exit 1; fi
cat > "$work/nginx.conf" <<NGINX
pid $work/nginx.pid;
error_log $work/error.log;
daemon off;
events {}
http {
    access_log off;
    server {
        listen 127.0.0.1:$port;
        location /headers { return 200 "\$http_host / \$http_x_forwarded_proto / \$http_x_forwarded_for"; }
        location /health { return 200 '{"ready":true}'; }
        location /api/v1/bootstrap { return 200 '{"api_version":1}'; }
        location /api/v1/ui/settings { return 200 '{"language":"ru"}'; }
    }
    include $work/vhost.conf;
}
NGINX
# Competing default host redirects all unknown requests, including IPv6.
{
    echo 'server {'
    listen_lines '34269 default_server'
    # shellcheck disable=SC2016
    echo '    server_name other.invalid; return 301 https://other.invalid$request_uri; }'
} > "$work/default.conf"
sed -i "/include .*vhost.conf/i\    include $work/default.conf;" "$work/nginx.conf"
for phase in acme pem; do
    if [[ $phase == acme ]]; then proxy_config; else proxy_config "$work/cert" "$work/key"; fi |
        sed -e 's/:80;/:34269;/' -e 's/:443 ssl;/:34270 ssl;/' > "$work/vhost.conf"
    # A valid main config is not enough if conf.d/*.conf is not included.
    (
        # reload_proxy calls the wrappers below from the sourced installer.
        # shellcheck disable=SC2329,SC2317
        nginx(){ command nginx -c "$work/nginx.conf" -p "$work" "$@"; }
        # shellcheck disable=SC2329,SC2317
        systemctl(){ :; }
        proxy=$work/vhost.conf
        reload_proxy
        proxy=$work/ignored.conf
        cp "$work/vhost.conf" "$proxy"
        if reload_proxy 2>"$work/ignored.log"; then exit 1; fi
        grep -q 'ignored.conf' "$work/ignored.log"
    )
    nginx -t -c "$work/nginx.conf" -p "$work"
    nginx -c "$work/nginx.conf" -p "$work" &
    pid=$!
    probe_acme 34269
    if [[ $phase == acme ]]; then
        source=other.invalid
        if probe_acme 34269 2>"$work/redirect"; then exit 1; fi
        grep -q 'HTTP 301' "$work/redirect"
        source=test.invalid
    fi
    if [[ $phase == pem ]]; then
        verify_cabinet 34270
        for ipaddr in "${probes[@]}"; do
            status=$(curl --max-time 5 --resolve "test.invalid:34270:$ipaddr" --noproxy '*' -sS --cacert "$work/cert" -H 'Host: unrelated.invalid' -o /dev/null -w '%{http_code}' https://test.invalid:34270/health)
            [[ $status == 421 ]]
            curl --max-time 5 --resolve "test.invalid:34270:$ipaddr" --noproxy '*' -fs --cacert "$work/cert" -H 'X-Forwarded-For: 192.0.2.1' https://test.invalid:34270/headers | grep -Fxq 'test.invalid / https / '
        done
    fi
    kill -QUIT "$pid"
    wait "$pid"
    pid=
done
echo "ACME and TLS without redirection passed on ${probes[*]}"
