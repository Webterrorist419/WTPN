#!/usr/bin/env bash
# Native binary installer. Run with bash, as root on the target machine.
set -euo pipefail
umask 077
default_release=rust-v0.3.10
fail(){ printf 'Ошибка установки. %s\n' "$*" >&2; exit 1; }
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || fail "Требуется Linux x86-64"
[[ $EUID -eq 0 ]] || fail "Запустите через sudo bash"
[[ -d /run/systemd/system ]] || fail "Нужен systemd"
# BEGIN native HTTPS helpers
check_certificate(){
    local domain=$1 cert=$2 private=$3
    [[ -s $cert && -s $private ]] || return 1
    openssl x509 -in "$cert" -noout -checkend 0 >/dev/null || return 1
    openssl x509 -in "$cert" -noout -checkhost "$domain" | grep -Fq "does match certificate" || return 1
    local pub key
    pub=$(openssl x509 -in "$cert" -noout -pubkey) || return 1
    key=$(openssl pkey -in "$private" -passin pass: -pubout) || return 1
    [[ -n $pub && $pub == "$key" ]]
}
local_ip(){
    local family=$1 value=$2 bits=32
    if [[ $family == 6 ]]; then
        [[ $value == *:* && $value =~ ^[0-9A-Fa-f:]+$ ]] || return 1
        bits=128
    else
        [[ $value =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || return 1
    fi
    ip -o "-$family" addr show to "$value/$bits" 2>/dev/null |
        awk '!/ tentative | dadfailed / && !found {split($4,a,"/"); print a[1]; found=1} END{exit !found}'
}
prepare_listeners(){
    local bind family ipaddr dns
    listeners=()
    probes=()
    dns=$(timeout 5 getent ahosts "$source" 2>/dev/null | awk '$2=="STREAM" && !seen[$1]++ {print $1}') || dns=
    for family in 4 6; do
        if [[ $family == 4 ]]; then bind=$ipv4; else bind=$ipv6; fi
        if [[ $bind != '-' && $bind != '*' ]]; then
            bind=$(local_ip "$family" "$bind") || { printf 'IPv%s не назначен этому серверу или указан неверно.\n' "$family" >&2; return 1; }
        fi
        local matched=no
        while read -r ipaddr; do
            [[ -n $ipaddr ]] || continue
            if [[ $family == 4 && $ipaddr == *:* ]] || [[ $family == 6 && $ipaddr != *:* ]]; then continue; fi
            if [[ $bind == '-' ]]; then
                printf 'Для %s найден IPv%s %s, но IPv%s отключён. Проверьте DNS.\n' "$source" "$family" "$ipaddr" "$family" >&2
                continue
            fi
            if [[ $bind != '*' && $bind != "$ipaddr" ]]; then
                printf 'DNS %s указывает на %s. Выбран %s. Проверьте DNS или проброс портов.\n' "$source" "$ipaddr" "$bind" >&2
            fi
            if [[ $bind == '*' ]] && local_ip "$family" "$ipaddr" >/dev/null; then
                if [[ $family == 6 ]]; then ipaddr="[$ipaddr]"; fi
                probes+=("$ipaddr")
                matched=yes
            fi
        done <<< "$dns"
        [[ $bind != '-' ]] || continue
        if [[ $bind == '*' ]]; then
            if [[ $family == 4 ]]; then
                listeners+=('0.0.0.0')
                [[ $matched == yes ]] || probes+=('127.0.0.1')
            else
                listeners+=('[::]')
                [[ $matched == yes ]] || probes+=('[::1]')
            fi
        else
            if [[ $family == 6 ]]; then bind="[$bind]"; fi
            listeners+=("$bind")
            probes+=("$bind")
        fi
    done
    (( ${#listeners[@]} )) || { printf 'Нужен хотя бы один адрес сайта.\n' >&2; return 1; }
}
listen_lines(){
    local bind
    for bind in "${listeners[@]}"; do printf '    listen %s:%s;\n' "$bind" "$1"; done
}
probe_site(){
    local scheme=$1 number=$2 path=$3 expected=$4 addr attempt body status
    for addr in "${probes[@]}"; do
        for attempt in 1 2 3 4 5; do
            status=$(curl -ksS --noproxy '*' --resolve "$source:$number:$addr" --max-time 4 \
                -o "$work/check-response" -w '%{http_code}' "$scheme://$source:$number/$path" 2>/dev/null) || status=000
            if [[ $status == 200 ]]; then
                body=$(head -c 8192 "$work/check-response")
                if [[ $scheme == http && $body == "$expected" ]] || [[ $scheme == https && -n $expected && $body == *"$expected"* ]]; then break; fi
            fi
            if (( attempt == 5 )); then
                printf 'Проверка %s/%s через %s:%s не прошла (HTTP %s). Проверьте listen, server_name и перенаправления nginx.\n' "$source" "$path" "$addr" "$number" "$status" >&2
                return 1
            fi
            sleep 0.4
        done
    done
}
probe_acme(){
    local dir=$challenge/.well-known/acme-challenge file result=0
    file=$(mktemp "$dir/wtpn-check-XXXXXXXXXXXX") || return 1
    printf '%s' "${file##*/}" > "$file" && chmod 644 "$file" &&
        probe_site http "$1" ".well-known/acme-challenge/${file##*/}" "${file##*/}" || result=1
    rm -f -- "$file"
    return "$result"
}
proxy_config(){
    local cert=${1:-} key=${2:-} fallback='return 404;'
    if [[ -n $cert ]]; then fallback="return 308 https://$source\$request_uri;"; fi
    cat <<CONF
$owner
server {
$(listen_lines 80)
    server_name $source;
    if (\$host != "$source") { return 421; }
    location ^~ /.well-known/acme-challenge/ { root $challenge; }
    location / { $fallback }
}
CONF
    [[ -n $cert ]] || return 0
    cat <<CONF
server {
$(listen_lines '443 ssl')
    server_name $source;
    if (\$host != "$source") { return 421; }
    ssl_certificate $cert;
    ssl_certificate_key $key;
    ssl_protocols TLSv1.2 TLSv1.3;
    client_max_body_size 21m;
    add_header X-Content-Type-Options nosniff always;
    location / {
        proxy_pass http://127.0.0.1:$port;
        proxy_http_version 1.1;
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-Proto https;
        proxy_set_header X-Forwarded-For "";
        proxy_set_header Forwarded "";
        proxy_buffering off;
        proxy_read_timeout 90s;
    }
}
CONF
}
reload_proxy(){
    local report
    report=$(nginx -t 2>&1) || { printf '%s\n' "$report" >&2; return 1; }
    if [[ $report == *"conflicting server name"* ]]; then printf '%s\n' "$report" >&2; return 1; fi
    if [[ -f $proxy ]] && ! nginx -T 2>/dev/null | grep -Fx "# configuration file $proxy:" >/dev/null; then
        printf 'nginx не подключил %s. Проверьте include /etc/nginx/conf.d/*.conf в секции http.\n' "$proxy" >&2
        return 1
    fi
    systemctl enable nginx && systemctl reload-or-restart nginx
}
# Only trust published nginx.org primary signing keys. apt verifies the signed
# package index and its hashes. Never fall back to a distribution nginx package.
nginx_keyring(){
    local input=$1 output=$2
    mkdir -m700 "$work/gpg"
    gpg --homedir "$work/gpg" --batch --show-keys --with-colons "$input" |
        awk -F: '$1=="pub"{primary=1; next} primary && $1=="fpr" {
            primary=0
            if ($10!="8540A6F18833A80E9C1653A42FD21310B49F6B46" &&
                $10!="573BFD6B3D8FBC641079A6ABABF5BD827BD9BF62" &&
                $10!="9E9BE90EACBCDE69FE9B204CBCDCD8A38D88A2B3") bad=1
            count++
        } END {exit (bad || !count || primary)}' || fail "Ключ nginx.org не прошёл проверку отпечатков"
    gpg --homedir "$work/gpg" --batch --dearmor --output "$output" "$input"
}
nginx_plan(){
    local package
    while read -r package; do
        case ${package%%:*} in
            nginx-common|nginx-core) ;;
            *) fail "APT хочет удалить $package при замене nginx. Проверьте совместимость модулей. Пакеты не удалены." ;;
        esac
    done < <(awk '$1=="Remv" || $1=="Purg" {print $2}' "$1")
}
nginx_official(){
    local distro codename repo key list pref version installed file backup='' other=''
    local -a deps=(ca-certificates curl gnupg openssl iproute2)
    # shellcheck disable=SC1091
    . /etc/os-release
    distro=${ID:-}
    codename=${VERSION_CODENAME:-}
    case "$distro" in
        debian) deps+=(debian-archive-keyring) ;;
        ubuntu) deps+=(ubuntu-keyring) ;;
        *) fail "Для автоматической установки nginx с nginx.org нужен Debian или Ubuntu" ;;
    esac
    [[ $codename =~ ^[a-z]+$ ]] || fail "Не определено кодовое имя ОС"
    [[ $tls_mode != acme ]] || deps+=(lego)
    repo=https://nginx.org/packages/mainline/$distro
    key=/etc/apt/keyrings/wtpn-nginx.gpg
    list=/etc/apt/sources.list.d/wtpn-nginx.list
    pref=/etc/apt/preferences.d/wtpn-nginx
    for file in "$key" "$list" "$pref"; do
        [[ ! -L $file ]] || fail "Ссылка вместо файла $file"
    done
    printf '📦 Установка nginx mainline с nginx.org для %s %s\n' "$distro" "$codename"
    export DEBIAN_FRONTEND=noninteractive
    apt-get update
    apt-get install -y --no-install-recommends --no-remove "${deps[@]}"
    curl -fsSL --proto '=https' --proto-redir '=https' --connect-timeout 12 --max-time 60 --retry 2 \
        https://nginx.org/keys/nginx_signing.key -o "$work/nginx.asc"
    nginx_keyring "$work/nginx.asc" "$work/nginx.gpg"
    install -d -m755 /etc/apt/keyrings
    install -m644 "$work/nginx.gpg" "$key"
    printf 'deb [arch=amd64 signed-by=%s] %s %s nginx\n' "$key" "$repo" "$codename" > "$work/nginx.list"
    # Respect existing nginx.org sources, including deb822 and custom key paths.
    for file in /etc/apt/sources.list /etc/apt/sources.list.d/*.{list,sources}; do
        [[ -f $file && $file != "$list" ]] || continue
        if awk -v url="$repo" '!/^[[:space:]]*#/ && index($0,url) {ok=1} END{exit !ok}' "$file"; then other=$file; break; fi
    done
    if [[ -z $other ]]; then
        install -m644 "$work/nginx.list" "$list"
        printf 'Package: nginx nginx-module-*\nPin: origin nginx.org\nPin-Priority: 900\n' > "$work/nginx.pref"
        install -m644 "$work/nginx.pref" "$pref"
    fi
    local -a repo_options=(-o "Dir::Etc::sourcelist=$work/nginx.list" -o Dir::Etc::sourceparts=- -o APT::Get::List-Cleanup=0)
    # Refresh the exact upstream index even if nginx is already installed.
    apt-get "${repo_options[@]}" -o APT::Update::Error-Mode=any update
    version=$(apt-cache "${repo_options[@]}" madison nginx | awk -v url="$repo" '$5==url && !found {print $3;found=1}')
    [[ -n $version ]] || fail "Нет пакета nginx.org для $distro $codename"
    installed=$(dpkg-query -W -f='${Version}' nginx 2>/dev/null || :)
    if [[ -n $installed ]] && dpkg --compare-versions "$installed" gt "$version"; then
        fail "Уже установлен nginx $installed новее версии $version. Автоматическое понижение отключено."
    fi
    if command -v nginx >/dev/null; then nginx -t; fi
    LC_ALL=C apt-get -s --no-install-recommends install "nginx=$version" > "$work/nginx.plan"
    nginx_plan "$work/nginx.plan"
    if [[ -d /etc/nginx && $installed != "$version" ]]; then
        [[ -d /var/backups ]] || install -d -m755 /var/backups
        backup=$(mktemp -d /var/backups/wtpn-nginx-XXXXXXXX)
        cp -a /etc/nginx "$backup/"
        printf 'Сохранена копия настроек nginx — %s/nginx\n' "$backup"
    fi
    apt-get install -y --no-install-recommends -o Dpkg::Options::=--force-confold "nginx=$version"
    if [[ -n $backup && -f $backup/nginx/nginx.conf ]] && ! cmp -s "$backup/nginx/nginx.conf" /etc/nginx/nginx.conf; then
        cp -a --remove-destination "$backup/nginx/nginx.conf" /etc/nginx/nginx.conf
    fi
    nginx -t
    if [[ $installed != "$version" ]] && systemctl is-active --quiet nginx; then
        local pid
        pid=$(systemctl show -p MainPID --value nginx)
        if [[ $pid =~ ^[1-9][0-9]*$ && ! /proc/$pid/exe -ef /usr/sbin/nginx ]]; then
            systemctl restart nginx
        fi
    fi
    printf '✅ nginx.org mainline %s\n' "$version"
}
tls_preflight(){
    local file
    for file in "$proxy" "$timer" "$renew"; do
        [[ ! -L $file ]] || fail "Ссылка вместо конфигурации HTTPS"
        if [[ -e $file ]]; then
            [[ -f $file && $(head -n1 "$file") == "$owner" ]] || fail "Настройка $file создана вручную"
        fi
    done
    [[ $tls_mode != external ]] || return 0
    case "$tls_mode" in
        pem) [[ -f $pem && -f $pkey ]] || fail "Нужны полная цепочка сертификата PEM и ключ" ;;
        acme)
            [[ $email =~ ^[a-zA-Z0-9._+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,63}$ && $consent == --accept-tos ]] || fail "Для Let's Encrypt укажите email и --accept-tos" ;;
        *) fail "Выберите external, pem или acme" ;;
    esac
    nginx_official
    prepare_listeners || fail "Проверьте адреса сайта"
    if [[ $tls_mode == pem ]]; then
        check_certificate "$source" "$pem" "$pkey" || fail "Проверьте домен, срок и соответствие закрытого ключа сертификату"
        install -m600 -- "$pem" "$work/chain"
        install -m600 -- "$pkey" "$work/key"
    fi
    nginx -t
}
save_tls(){
    local file
    mkdir "$snapshot/https"
    for file in "$proxy" "$timer" "$renew"; do
        if [[ -f $file ]]; then cp -a -- "$file" "$snapshot/https/"; fi
    done
    if systemctl is-enabled --quiet "${timer##*/}" 2>/dev/null; then touch "$snapshot/https/enabled"; fi
}
restore_tls(){
    local saved=$1 file
    [[ -d $saved/https ]] || return 0
    for file in "$proxy" "$timer" "$renew"; do
        if [[ -L $file ]] || { [[ -e $file ]] && [[ $(head -n1 "$file") != "$owner" ]]; }; then fail "Конфигурация HTTPS была изменена"; fi
    done
    if [[ -f $timer ]]; then systemctl disable --now "${timer##*/}" || :; fi
    for file in "$proxy" "$timer" "$renew"; do
        if [[ -f $saved/https/${file##*/} ]]; then
            install -m644 -- "$saved/https/${file##*/}" "$file"
        elif [[ -f $file ]]; then
            rm -- "$file"
        fi
    done
    systemctl daemon-reload
    if [[ -f $saved/https/enabled ]]; then systemctl enable --now "${timer##*/}"; fi
    if command -v nginx >/dev/null && systemctl is-active --quiet nginx; then nginx -t && systemctl reload nginx; fi
}
apply_proxy(){
    local bundle cert key
    if [[ -f $timer ]]; then systemctl disable --now "${timer##*/}" || return 1; fi
    if [[ -f $renew ]]; then rm -f -- "$timer" "$renew" && systemctl daemon-reload || return 1; fi
    if [[ $tls_mode == external ]]; then
        if [[ -f $proxy ]]; then rm -- "$proxy" && reload_proxy || return 1; fi
        if [[ $action == web ]]; then
            printf 'Внешний HTTPS. Настройте прокси https://%s на http://127.0.0.1:%s самостоятельно. nginx не настроен установщиком.\n' "$source" "$port"
        fi
        return 0
    fi
    [[ ! -L $challenge && ! -L $secure && ! -L /etc/${prefix}-tls ]] || return 1
    install -d -m755 /etc/nginx/conf.d "$challenge" || return 1
    install -d -m700 "$secure" || return 1
    touch "$secure/.wtpn-managed" || return 1
    if [[ $tls_mode == pem ]]; then
        bundle=$(mktemp -d "$secure/pem-XXXXXXXX") || return 1
        cert=$bundle/fullchain.pem
        key=$bundle/privkey.pem
        install -m600 "$work/chain" "$cert" && install -m600 "$work/key" "$key" || return 1
    else
        local client
        client=$(command -v lego) || return 1
        [[ ! -L $challenge/.well-known && ! -L $challenge/.well-known/acme-challenge ]] || return 1
        install -d -m755 "$challenge/.well-known" "$challenge/.well-known/acme-challenge" || return 1
        proxy_config > "$work/proxy" && install -m644 "$work/proxy" "$proxy" && reload_proxy || return 1
        probe_acme 80 || return 1
        cert=$secure/certificates/$source.crt
        key=$secure/certificates/$source.key
        local opts=(--accept-tos --email "$email" --domains "$source" --path "$secure" --http --http.webroot "$challenge")
        if [[ -s $cert && -s $key ]]; then
            (umask 022; "$client" "${opts[@]}" renew --days 30) || return 1
        else
            (umask 022; "$client" "${opts[@]}" run) || return 1
        fi
        cat > "$work/renew" <<UNIT
$owner
[Unit]
Description=Renew WTPN certificate ($name)
After=network-online.target nginx.service
[Service]
Type=oneshot
UMask=0022
ExecStart=$client ${opts[*]} renew --days 30
ExecStartPost=/usr/sbin/nginx -t
ExecStartPost=/usr/bin/systemctl reload nginx
UNIT
        cat > "$work/timer" <<UNIT
$owner
[Unit]
Description=Renew WTPN certificate ($name)
[Timer]
OnCalendar=daily
RandomizedDelaySec=2h
Persistent=true
[Install]
WantedBy=timers.target
UNIT
        install -m644 "$work/renew" "$renew" && install -m644 "$work/timer" "$timer" || return 1
        systemctl daemon-reload && systemctl enable --now "${timer##*/}" || return 1
    fi
    check_certificate "$source" "$cert" "$key" || return 1
    proxy_config "$cert" "$key" > "$work/proxy" && install -m644 "$work/proxy" "$proxy" && reload_proxy || return 1
    verify_cabinet 443 || return 1
    printf '✅ Сайт https://%s настроен. Проверены nginx и API кабинета.\nКонфигурация nginx — %s\n' "$source" "$proxy"
}
verify_cabinet(){
    probe_site https "$1" health '"ready":true' &&
        probe_site https "$1" api/v1/bootstrap '"api_version":' &&
        probe_site https "$1" api/v1/ui/settings '"language":'
}
# END native HTTPS helpers
run_action() {
    if [[ -n ${BASH_EXECUTION_STRING:-} ]]; then
        bash -c "$BASH_EXECUTION_STRING" wtpn "$@"
    else
        bash "$0" "$@"
    fi
}
instance_service() {
    local service=$1 folder=$2 account=$3
    [[ -f $service && ! -L $service ]] &&
        grep -Fxq "User=$account" "$service" &&
        grep -Fq "$folder/" "$service"
}
managed_service() {
    local service=$1 folder=$2 account=$3
    [[ -f $service && ! -L $service && -d $folder && ! -L $folder ]] || return 1
    grep -Fxq "User=$account" "$service" || return 1
    if grep -Fxq "WorkingDirectory=$folder" "$service"; then
        local parent=${folder%/*}
        grep -Fxq "ExecStart=$folder/${parent##*/}" "$service"
    else
        [[ $account == yadreno-* ]] &&
            grep -Fxq "WorkingDirectory=$folder/app" "$service" &&
            grep -Fxq "ExecStart=$folder/venv/bin/python $folder/app/main.py" "$service"
    fi
}
# An instance can outlive its unit file. Discovery must not rely on the
# exact ExecStart signature required for destructive operations.
instance_files() {
    local folder=$1 file
    for file in "$folder/rust-config.json" "$folder/instance.json" "$folder/data/vpn_bot.db"; do
        [[ ! -L $file && -f $file ]] && return 0
    done
    return 1
}
# Match ASCII account names consistently across server locales.
valid_instance_name() {
    local LC_ALL=C
    [[ ${#1} -le $2 && $1 =~ ^[a-z][a-z0-9_-]*$ ]]
}
normalize_install_name() {
    local LC_ALL=C value=$1 dash
    # UTF-8 bytes also work when the server does not have a UTF-8 locale.
    for dash in $'\xe2\x80\x90' $'\xe2\x80\x91' $'\xe2\x80\x92' $'\xe2\x80\x93' $'\xe2\x80\x94' $'\xe2\x88\x92'; do
        value=${value//"$dash"/-}
    done
    value=${value//$'\xc2\xa0'/ }
    value=${value//$'\xe2\x80\xaf'/ }
    value=${value//$'\xe2\x80\x8b'/}
    value=${value//$'\xef\xbb\xbf'/}
    value=${value#"${value%%[![:space:]]*}"}
    value=${value%"${value##*[![:space:]]}"}
    printf '%s' "$value"
}
list_instances() {
    local LC_ALL=C prefix root folder name unit service account state note
    instances=()
    removable=()
    printf '\nУстановленные экземпляры\n'
    for prefix in wtpn yadrenovpn; do
        root=/opt/$prefix
        [[ -d $root && ! -L $root ]] || continue
        for folder in "$root"/*; do
            [[ -d $folder && ! -L $folder && ! -L $folder/data ]] || continue
            name=${folder##*/}
            valid_instance_name "$name" 24 || continue
            unit=$prefix-$name.service
            service=/etc/systemd/system/$unit
            account=wtpn-$name
            if [[ $prefix == yadrenovpn ]]; then account=yadreno-$name; fi

            note=
            if [[ -f $folder/rust-config.json ]] && grep -Eq '"(edition|WTPN_EDITION)"[[:space:]]*:[[:space:]]*"free"' "$folder/rust-config.json"; then note=' · FREE WTPN'; fi
            if managed_service "$service" "$folder" "$account"; then
                removable+=("$prefix/$name")
            elif instance_files "$folder" || instance_service "$service" "$folder" "$account"; then
                note=' · нестандартная служба, удаление отключено'
                if [[ ! -f $service ]]; then note=' · нет локального файла службы, удаление отключено'; fi
            else
                continue
            fi
            if [[ -f $folder/rust-config.json ]] && grep -Eq '"web_origin"[[:space:]]*:[[:space:]]*"https://' "$folder/rust-config.json"; then
                if [[ -s /etc/nginx/conf.d/$prefix-$name.conf ]]; then
                    note+=' · nginx WTPN'
                else
                    note+=' · нет конфига nginx WTPN (пункт 7 или внешний прокси)'
                fi
            fi
            instances+=("$prefix/$name")
            state=$(systemctl is-active "$unit" 2>/dev/null || :)
            case $state in
                active) state=работает ;;
                inactive) state=остановлен ;;
                failed) state=ошибка ;;
                activating) state=запускается ;;
                deactivating) state=останавливается ;;
                *) state='статус неизвестен' ;;
            esac
            printf '%2d. %s · %s · %s%s\n' "${#instances[@]}" "$name" "$prefix" "$state" "$note"
        done
    done
    if (( ! ${#instances[@]} )); then printf 'Нет установленных ботов в /opt/wtpn и /opt/yadrenovpn\n'; fi
}
remove_instance() {
    managed_service "$service" "$folder" "$account" || fail "Неизвестная служба $unit"
    [[ $source == "$name" ]] || fail "Подтвердите удаление"
    exec 9>/run/yadrenovpn-install.lock
    flock -n 9 || fail "Уже запущен установщик"
    tls_preflight
    [[ ! -L /etc/${prefix}-tls && ! -L $secure && ! -L $challenge ]] || fail "Ссылка в пути HTTPS"
    local record home
    record=$(getent passwd "$account" || :)
    if [[ -n $record ]]; then
        home=$(cut -d: -f6 <<< "$record")
        [[ ( $home == "$folder" || ( $prefix == yadrenovpn && $home == /nonexistent ) ) && $(cut -d: -f3 <<< "$record") != 0 ]] || fail "Проверьте владельца $account"
    fi
    if [[ -f $timer ]]; then systemctl disable --now "${timer##*/}"; fi
    if [[ -f $renew ]]; then systemctl stop "${renew##*/}"; fi
    systemctl disable --now "$unit"
    if [[ -f $proxy ]]; then
        rm -- "$proxy"
        nginx -t
        if systemctl is-active --quiet nginx; then systemctl reload nginx; fi
    fi
    if [[ -n $record ]]; then userdel "$account"; fi
    rm -rf --one-file-system -- "$folder"
    if [[ -f $secure/.wtpn-managed || -d $secure/certificates || -d $secure/accounts ]] ||
        compgen -G "$secure/pem-????????" >/dev/null; then
        rm -rf --one-file-system -- "$secure"
    fi
    # The ACME webroot may contain unrelated content. Only prune empty directories.
    if [[ -d $challenge && ! -L $challenge/.well-known ]]; then
        rmdir --ignore-fail-on-non-empty "$challenge/.well-known/acme-challenge" "$challenge/.well-known" "$challenge" 2>/dev/null || :
    fi
    rm -f -- "$service" "$timer" "$renew"
    systemctl daemon-reload
    printf 'Удалён экземпляр %s\n' "$name"
}
valid_site_host(){
    local domain=$1
    [[ ${#domain} -le 253 && $domain =~ ^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$ ]]
}
web_menu(){
    local selected=$1 host mode first second v4 v6 default6='-'
    while true; do
        read -rp '🌐 Ваш домен сайта (Enter — пропустить) > ' host || return 0
        [[ -n $host ]] || return 0
        host=${host,,}
        host=${host#https://}
        host=${host%/}
        valid_site_host "$host" && break
        printf 'Введите свой домен без пути и порта, например vpn.example.org.\n'
    done
    printf 'Сайт будет использовать https://%s\n' "$host"
    cat <<'WTPN_TLS'
╭────────────────────────────────────────────╮
│  🔐  Настройка HTTPS                       │
├────────────────────────────────────────────┤
│   1  🔒  nginx + Let's Encrypt  [Enter]     │
│   2  📁  nginx + свой сертификат PEM       │
│   3  🌐  Уже есть внешний HTTPS-прокси     │
│   0  🚪  Назад                             │
╰────────────────────────────────────────────╯
WTPN_TLS
    printf 'Пункты 1 и 2 устанавливают свежий nginx с nginx.org и создают конфиг сайта.\n'
    while true; do
        read -rp 'Способ подключения [1] > ' mode || return 1
        mode=${mode:-1}
        case $mode in
            1|2) break ;;
            3)
                printf '⚠️ Внешний прокси настраивается вручную. Конфиг и таймер WTPN для этого сайта будут отключены.\n'
                read -rp 'Чтобы продолжить без настройки nginx, введите ДА > ' second || return 1
                [[ $second == ДА ]] || { printf 'Настройки не изменены.\n'; return 0; }
                run_action web "$selected" "$host" external
                return ;;
            0) printf 'Настройка сайта отменена.\n'; return 0 ;;
            *) printf 'Введите 1, 2, 3 или 0.\n' ;;
        esac
    done
    if command -v ip >/dev/null; then
        printf 'Адреса сервера\n'
        ip -o addr show scope global | awk '{split($4,a,"/");print "  " $2 "  " a[1]}'
    fi
    timeout 5 getent ahosts "$host" | awk '$2=="STREAM" && !seen[$1]++ {print "DNS  " $1}' || :
    if grep -q . /proc/net/if_inet6 2>/dev/null; then default6='*'; fi
    printf 'Если на том же IP уже работают сайты с listen 80 и 443 без IP, используйте * для совместной работы.\n'
    printf 'Введите локальный IP без маски и скобок. * — все адреса семейства, - — отключить.\n'
    read -rp 'IPv4 сайта [*] > ' v4 || return 0
    read -rp "IPv6 сайта [$default6] > " v6 || return 0
    v4=${v4:-'*'}
    v6=${v6:-$default6}
    if [[ $mode == 2 ]]; then
        read -rp 'Полная цепочка сертификата > ' first || return 0
        read -rp 'Закрытый ключ > ' second || return 0
        run_action web "$selected" "$host" pem "$first" "$second" "$v4" "$v6"
    else
        read -rp "Контакт для сертификата Let's Encrypt > " first || return 0
        read -rp "Для принятия условий Let's Encrypt (https://letsencrypt.org/repository/) введите ДА > " second || return 0
        [[ $second == ДА ]] || { printf 'Сертификат не запрошен. Настройки сайта не изменены.\n'; return 0; }
        run_action web "$selected" "$host" acme "$first" --accept-tos "$v4" "$v6"
    fi
}
menu() {
    while true; do
        cat <<'WTPN_MENU'

╭────────────────────────────────────────────╮
│  🚀  WTPN   ·   Управление ботами          │
├────────────────────────────────────────────┤
│   1  📦  Установить экземпляр              │
│   2  📋  Список и статус                   │
│   3  🟢  Запустить                         │
│   4  🔴  Остановить                        │
│   5  🔄  Перезапустить                     │
│   6  📜  Журнал                            │
├────────────────────────────────────────────┤
│   7  🌐  Настроить сайт и nginx            │
│   8  🌙  Отключить сайт                    │
├────────────────────────────────────────────┤
│   9  📥  Обновить                          │
│  10  🕒  Откатить обновление               │
│  11  💾  Восстановить базу                 │
│  15  💾  Создать копию базы                │
├────────────────────────────────────────────┤
│  12  🧹  Удалить один экземпляр            │
│  13  🚨  Удалить все экземпляры            │
├────────────────────────────────────────────┤
│   0  🚪  Выход                             │
╰────────────────────────────────────────────╯
WTPN_MENU
        list_instances
        read -rp 'Действие > ' choice || return 0
        case $choice in
            0) return 0 ;;
            2) continue ;;
            13)
                if (( ! ${#removable[@]} )); then printf 'Нет экземпляров для удаления\n'; continue; fi
                printf 'Будут удалены только следующие боты, их базы, настройки, сертификаты и резервные копии экземпляров.\n'
                printf '  %s\n' "${removable[@]}"
                read -rp 'Для подтверждения введите УДАЛИТЬ ВСЕ > ' action
                if [[ $action == 'УДАЛИТЬ ВСЕ' ]]; then
                    for selected in "${removable[@]}"; do run_action remove "$selected" "${selected#*/}" || break; done
                fi
                continue ;;
            1|3|4|5|6|7|8|9|10|11|12|15) ;;
            *) continue ;;
        esac
        if [[ $choice == 1 ]]; then
            cat <<'EDITIONS'
╭────────────────────────────────────────────╮
│          WTPN  ·  Выбор редакции           │
├────────────────────────────────────────────┤
│   1  💼  WTPN · коммерческая               │
│   2  🔑  FREE WTPN · бесплатная            │
│   0  ↩   Назад                             │
╰────────────────────────────────────────────╯
EDITIONS
            read -rp 'Редакция > ' edition
            case $edition in 1) edition=commercial ;; 2) edition=free ;; *) continue ;; esac
            printf 'Пример имени — ru-bot. Для возврата в меню введите 0.\n'
            while true; do
                read -rp 'Имя экземпляра > ' name || return 0
                name=$(normalize_install_name "$name")
                if [[ $name == 0 ]]; then continue 2; fi
                if [[ -z $name ]]; then
                    printf 'Введите непустое имя.\n'
                    continue
                fi
                if [[ $edition == free ]]; then name=free-$name; fi
                if valid_instance_name "$name" 21; then
                    printf 'Экземпляр — %s\n' "$name"
                    break
                fi
                if [[ $edition == free ]]; then
                    printf 'Для FREE введите от 1 до 16 символов без префикса free- (a-z, 0-9, дефис и подчёркивание).\n'
                else
                    printf 'Начните со строчной латинской буквы. Допустимо до 21 символа (a-z, 0-9, дефис и подчёркивание).\n'
                fi
            done
        else
            (( ${#instances[@]} )) || continue
            read -rp 'Номер экземпляра > ' action
            if [[ ! $action =~ ^[1-9][0-9]{0,5}$ ]] || (( action > ${#instances[@]} )); then printf 'Неверный номер\n'; continue; fi
            selected=${instances[action-1]}
            name=${selected#*/}
            if [[ $choice == 12 ]]; then
                local allowed=no item
                for item in "${removable[@]}"; do
                    if [[ $selected == "$item" ]]; then allowed=yes; break; fi
                done
                if [[ $allowed == no ]]; then printf 'Удаление отключено. Проверьте службу %s.\n' "$selected"; continue; fi
            fi
        fi
        case $choice in
            1)
                read -rp "Тег или каталог с архивом [$default_release] > " source
                source=${source:-$default_release}
                read -rp 'Язык (ar de en es fa fr id ja pt ru sk tr vi zh-CN zh-TW) [ru] > ' lang
                read -rp 'Telegram ID администраторов через запятую > ' admins
                read -rp 'Порт [авто] > ' port
                read -rsp 'Токен Telegram > ' token; printf '\n'
                lang=${lang:-ru}
                admins=${admins// /}
                if [[ ! $lang =~ ^[A-Za-z-]+$ || ! $admins =~ ^[1-9][0-9]*(,[1-9][0-9]*)*$ || ! $token =~ ^[0-9]+:[A-Za-z0-9_-]+$ || ! ${port:-null} =~ ^([0-9]+|null)$ ]]; then
                    unset token; printf 'Неверные параметры\n'; continue
                fi
                tmp=$(mktemp)
                trap 'rm -f -- "$tmp"' EXIT
                printf '{"edition":"%s","bot_token":"%s","admin_ids":[%s],"language":"%s","database":"data/vpn_bot.db","telegram_api":["https://api.telegram.org"],"web_port":%s}\n' "$edition" "$token" "$admins" "$lang" "${port:-null}" > "$tmp"
                unset token
                if run_action install "$name" "$source" "$tmp"; then
                    rm -f -- "$tmp"; trap - EXIT
                    web_menu "wtpn/$name" || printf '⚠️ Бот установлен, настройка сайта не завершена. Повторите через пункт 7.\n' >&2
                else
                    rm -f -- "$tmp"; trap - EXIT
                fi ;;
            3|4|5|6)
                case $choice in 3) action=start;; 4) action=stop;; 5) action=restart;; 6) action=logs;; esac
                run_action "$action" "$selected" || : ;;
            15) run_action backup "$selected" || : ;;
            7) web_menu "$selected" || printf '⚠️ Настройка сайта не завершена. Проверьте ошибку выше и повторите через пункт 7.\n' >&2 ;;
            8) run_action web-off "$selected" || : ;;
            9) read -rp "Тег или каталог с архивом [$default_release] > " source
               source=${source:-$default_release}
               run_action upgrade "$selected" "$source" || : ;;
            10) read -rp 'Для отката данных повторите имя > ' action
                if [[ $action == "$name" ]]; then run_action rollback "$selected" || :; fi ;;
            12) printf 'Будут удалены бот %s, база, настройки, сертификаты и резервные копии экземпляра.\n' "$selected"
                read -rp 'Для удаления повторите имя > ' action
                if [[ $action == "$name" ]]; then run_action remove "$selected" "$action" || :; fi ;;
            11) read -rp 'Путь к сохранённой базе SQLite > ' source
                read -rp 'Для замены базы повторите имя > ' action
                if [[ $action == "$name" ]]; then run_action restore-db "$selected" "$source" || :; fi ;;
        esac
    done
}
if [[ $# == 0 || $1 == menu ]]; then menu; exit 0; fi
if [[ $1 == list ]]; then list_instances; exit 0; fi
action=${1:-}
name=${2:-}
source=${3:-}
config=${4:-}
# Numbered menu choices carry the installation root as well as the name.
# Bare names remain supported by the command line.
prefix=
if [[ $action == install ]]; then
    name=$(normalize_install_name "$name")
    valid_instance_name "$name" 21 || fail "Имя должно начинаться с a-z и содержать до 21 символа (a-z, 0-9, дефис и подчёркивание)"
elif [[ $name == */* ]]; then
    prefix=${name%%/*}
    name=${name#*/}
    [[ $prefix == wtpn || $prefix == yadrenovpn ]] || fail "Неизвестный каталог экземпляра"
fi
valid_instance_name "$name" 24 || fail "Укажите имя экземпляра"
if [[ -z $prefix ]]; then
    prefix=wtpn
    if [[ -e /opt/yadrenovpn/$name || -e /etc/systemd/system/yadrenovpn-$name.service ]]; then
        [[ ! -e /opt/wtpn/$name && ! -e /etc/systemd/system/wtpn-$name.service ]] || fail "Совпадают имена двух экземпляров. Выберите номер в меню"
        prefix=yadrenovpn
    fi
fi
account=wtpn-$name
brand=WTPN
if [[ $prefix == yadrenovpn ]]; then
    account=yadreno-$name
    brand=YadrenoVPN
fi
root=/opt/$prefix
folder=$root/$name
unit=$prefix-$name.service
service=/etc/systemd/system/$unit
package=wtpn
if [[ $source == rust-v0.1.0-beta.1 || $source == rust-v0.1.0-beta.2 ]] ||
   [[ -d $source && ! -f $source/wtpn-x86_64-unknown-linux-musl.tar.gz && -f $source/yadrenovpn-x86_64-unknown-linux-musl.tar.gz ]]; then
    package=yadrenovpn
fi
archive=$package-x86_64-unknown-linux-musl.tar.gz
previous=$folder/rust-backups
if [[ $action == upgrade ]]; then
    for extdir in "$folder/app/custom_extensions" "$folder/custom_extensions"; do
        if [[ -d $extdir && ! -L $extdir ]] && [[ -n $(find "$extdir" -type f -name '*.py' -print -quit) ]]; then
            printf '%s\n' "Внимание! В $extdir есть расширения Python. Rust сохранит файлы, но не загрузит их. Для запуска перенесите модули по инструкции в RUST.md." >&2
        fi
    done
fi
owner="# Managed by $brand local manager: $name"
proxy=/etc/nginx/conf.d/$prefix-$name.conf
renew=/etc/systemd/system/$prefix-cert-$name.service
timer=/etc/systemd/system/$prefix-cert-$name.timer
secure=/etc/$prefix-tls/$name
challenge=/var/www/$prefix-$name
tls_mode=external
if [[ $action == web ]]; then
    tls_mode=${4:-}
    [[ -n $tls_mode ]] || fail "Укажите acme, pem или явно external. Для настройки nginx откройте пункт 7 меню."
fi
email=${5:-}
consent=${6:-}
pem=${5:-}
pkey=${6:-}
ipv4=${7:-'*'}
ipv6=${8:--}
if [[ $action == web && $# -lt 8 ]] && grep -q . /proc/net/if_inet6 2>/dev/null; then ipv6='*'; fi
for file in "$root" "$folder" "$service" "$folder/app" "$folder/app/config.py" "$folder/app/web_runtime" "$folder/data" "$folder/data/vpn_bot.db" "$folder/instance.json" "$folder/web_runtime" "$folder/rust-config.json" "$folder/$prefix" "$folder/$prefix.new" "$previous" "$previous/LAST"; do
    [[ ! -L $file ]] || fail "Символическая ссылка в пути установки"
done
exists=0
[[ ! -d $folder ]] || exists=1
case "$action" in
    install) [[ $exists == 0 && ! -e $service && -f $config ]] || fail "install NAME VERSION CONFIG.json требует новый экземпляр и конфигурацию" ;;
    remove) remove_instance; exit 0 ;;
    backup)
        instance_service "$service" "$folder" "$account" || fail "Проверьте службу"
        cd "$folder"
        runuser -u "$account" -- "./$prefix" --backup-db
        exit 0 ;;
    start|stop|restart|status|logs)
        [[ -f $service && -d $folder ]] || fail "Не найден каталог экземпляра или файл $service"
        instance_service "$service" "$folder" "$account" || fail "Служба не соответствует экземпляру"
        if [[ $action == logs ]]; then exec journalctl -u "$unit" --no-pager -n 100; fi
        exec systemctl "$action" "$unit" ;;
    upgrade|rollback|restore-db|web|web-off) [[ -f $service && -d $folder/data && -f $folder/data/vpn_bot.db ]] || fail "Не найдена старая установка"
        instance_service "$service" "$folder" "$account" || fail "Служба не соответствует экземпляру" ;;
    *) fail "install NAME VERSION CONFIG.json | upgrade NAME VERSION | rollback NAME" ;;
esac
if ! command -v curl >/dev/null || ! command -v tar >/dev/null || ! command -v gzip >/dev/null || ! command -v runuser >/dev/null || ! command -v flock >/dev/null || ! command -v useradd >/dev/null || [[ ! -s /etc/ssl/certs/ca-certificates.crt ]]; then
    apt-get update
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends curl ca-certificates tar gzip util-linux passwd
fi
exec 9>/run/yadrenovpn-install.lock
flock -n 9 || fail "Уже запущен установщик"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
rotate_upgrade_snapshots(){
    local old latest
    [[ ! -L $previous && $(realpath -e "$previous") == "$previous" ]] || return 1
    read -r latest < "$previous/LAST" || return 1
    [[ $snapshot == "$previous/$latest" && -s $snapshot/data/vpn_bot.db && -s $snapshot/service ]] || return 1
    # Only successful Rust upgrades opt into rotation. Never prune migration or restore points.
    [[ ! -e $snapshot/config.py && -f $snapshot/rust-config.json ]] || return 0
    touch "$snapshot/.automatic-upgrade" || return 1
    for old in "$previous"/snapshot-????????; do
        [[ ${old##*/} =~ ^snapshot-[A-Za-z0-9]{8}$ ]] || continue
        [[ -d $old && ! -L $old && ! $old -ef $snapshot ]] || continue
        [[ -f $old/.automatic-upgrade && ! -L $old/.automatic-upgrade && -s $old/service && -s $old/data/vpn_bot.db ]] || continue
        awk -v p="$old" '$5==p || index($5,p"/")==1 {exit 1}' /proc/self/mountinfo || continue
        rm -rf --one-file-system -- "$old" || return 1
    done
}
restore(){
    local saved=$1
    [[ -s $saved/service && -s $saved/data/vpn_bot.db ]] || fail "Резервная копия неполна"
    systemctl stop "$unit"
    # Preserve the state being rolled back, including journal and WAL.
    local archived
    archived=$(mktemp -d "$previous/before-rollback-XXXXXXXX")
    for item in data web_runtime rust-config.json "$prefix"; do
        if [[ -e $folder/$item ]]; then mv -- "$folder/$item" "$archived/"; fi
        if [[ -e $saved/$item ]]; then cp -a -- "$saved/$item" "$folder/"; fi
    done
    cp -a -- "$service" "$archived/service"
    install -m644 "$saved/service" "$service"
    systemctl daemon-reload
    systemctl reset-failed "$unit" || true
    if [[ -e $saved/enabled ]]; then systemctl enable "$unit"; else systemctl disable "$unit"; fi
    if [[ -e $saved/running ]]; then
        systemctl start "$unit"
        sleep 2
        systemctl is-active --quiet "$unit" || fail "Не удалось запустить прежнюю службу"
    fi
    restore_tls "$saved"
    printf 'Восстановлено из %s\n' "$saved"
}
if [[ $action == rollback ]]; then
    read -r nonce < "$previous/LAST"
    [[ $nonce =~ ^snapshot-[A-Za-z0-9]+$ ]] || fail "Неверная резервная копия"
    restore "$previous/$nonce"
    exit 0
fi
if [[ $action == web || $action == web-off || $action == restore-db ]]; then
    [[ -x $folder/$prefix && -s $folder/rust-config.json ]] || fail "Требуется установленная версия на Rust"
    cp -- "$folder/$prefix" "$work/wtpn"
    if [[ $action == restore-db ]]; then
        [[ -s $source && -f $source && ! -L $source && ! -s $source-wal && ! -s $source-journal ]] || fail "Нужна отдельная копия базы SQLite без незавершённых транзакций"
        head -c 16 "$source" | grep -aq 'SQLite format 3' || fail "Ожидается файл SQLite"
        cp -- "$source" "$work/db"
    else
        if [[ $action == web ]]; then
            valid_site_host "$source" || fail "Укажите домен HTTPS"
            new_origin="https://$source"
        else
            new_origin=off
        fi
        tls_preflight
        "$work/wtpn" web-config "$folder/rust-config.json" "$work/config.json" "$new_origin"
    fi
elif [[ -d $source ]]; then
    cp -- "$source/$archive" "$source/$archive.sha256" "$work/"
else
    [[ $source =~ ^rust-v[0-9]+\.[0-9]+\.[0-9]+([.-][A-Za-z0-9.-]+)?$ ]] || fail "Укажите тег rust-vX.Y.Z или каталог с готовой сборкой"
    url="https://github.com/Webterrorist419/WTPN/releases/download/$source"
    for filename in "$archive.sha256" "$archive"; do
        curl --fail --location --silent --show-error --proto '=https' --proto-redir '=https' --retry 3 --connect-timeout 15 --max-time 180 "$url/$filename" -o "$work/$filename"
    done
fi
if [[ $action == install || $action == upgrade ]]; then
(
    cd "$work"
    read -r hash filename < "$archive.sha256"
    [[ $hash =~ ^[[:xdigit:]]{64}$ && $filename == "$archive" ]] || fail "Неверный формат SHA-256"
    printf '%s  %s\n' "$hash" "$archive" | sha256sum -c -
    tar -xzf "$archive" --no-same-owner --no-same-permissions "$package"
    [[ -f $package && ! -L $package ]]
    if [[ $package != wtpn ]]; then mv -- "$package" wtpn; fi
    chmod 755 wtpn
    ./wtpn --version
)
fi
preserve_failed_install(){
    trap - ERR
    local saved
    if [[ -f $service ]]; then
        systemctl disable --now "$unit" || :
    fi
    saved=$(mktemp -d "$root/.failed-$name-XXXXXXXX")
    if [[ -f $service ]]; then mv -- "$service" "$saved/service"; systemctl daemon-reload; fi
    if [[ -d $folder ]]; then mv -- "$folder" "$saved/"; fi
    userdel "$account" || :
    printf 'Запуск прерван. Сохранены данные %s\n' "$saved" >&2
    exit 1
}
if [[ $action == install ]]; then
    [[ -d $root ]] || install -d -m711 "$root"
    "$work/wtpn" prepare-install "$config" "$work/config.json" "$root"
    if id "$account" >/dev/null 2>&1; then fail "Системный пользователь уже существует"; fi
    useradd --system --user-group --home-dir "$folder" --no-create-home --shell /usr/sbin/nologin "$account"
    trap preserve_failed_install ERR
    install -d -m750 -o root -g "$account" "$folder"
    install -d -m700 -o "$account" -g "$account" "$folder/data" "$folder/web_runtime"
    install -m640 -o root -g "$account" "$work/config.json" "$folder/rust-config.json"
else
    install -d -m700 "$previous"
    snapshot=$(mktemp -d "$previous/snapshot-XXXXXXXX")
    cp -a "$service" "$snapshot/service"
    if [[ $action == web || $action == web-off ]]; then save_tls; fi
    if [[ -f $folder/instance.json ]]; then cp -a "$folder/instance.json" "$snapshot/instance.json"; fi
    systemctl is-active --quiet "$unit" && touch "$snapshot/running"
    systemctl is-enabled --quiet "$unit" && touch "$snapshot/enabled"
    if [[ ! -f $folder/rust-config.json ]]; then
        [[ -s $folder/app/config.py ]] || fail "Нет config.py"
        "$work/wtpn" import-config "$folder/app/config.py" "$work/config.json"
        cp -a "$folder/app/config.py" "$snapshot/config.py"
    fi
    systemctl stop "$unit"
    trap 'if [[ -e $snapshot/running ]]; then systemctl start "$unit"; fi' ERR
    for item in data web_runtime rust-config.json "$prefix"; do
        if [[ -e $folder/$item ]]; then cp -a -- "$folder/$item" "$snapshot/"; fi
    done
    [[ -s $snapshot/data/vpn_bot.db ]]
    printf '%s\n' "$(basename "$snapshot")" > "$previous/LAST"
    trap 'trap - ERR; restore "$snapshot"; exit 1' ERR
    if [[ -f $work/config.json ]]; then
        install -m640 -o root -g "$account" "$work/config.json" "$folder/rust-config.json"
        if [[ -d $folder/app/web_runtime && ! -e $folder/web_runtime ]]; then cp -a "$folder/app/web_runtime" "$folder/web_runtime"; fi
    fi
    install -d -m700 -o "$account" -g "$account" "$folder/web_runtime"
    if [[ $action == restore-db ]]; then
        for tail in '' -wal -shm -journal; do
            if [[ -e $folder/data/vpn_bot.db$tail ]]; then mv -- "$folder/data/vpn_bot.db$tail" "$snapshot/pre-restore$tail"; fi
        done
        install -m600 -o "$account" -g "$account" "$work/db" "$folder/data/vpn_bot.db"
    fi
fi
install -m755 "$work/wtpn" "$folder/$prefix.new"
mv -f -- "$folder/$prefix.new" "$folder/$prefix"
cd "$folder"
mode=--check-installed
if [[ $action == install || $action == web || $action == web-off ]]; then mode=--apply-web; fi
check=$(runuser -u "$account" -- "./$prefix" "$mode")
port=${check##*port=}
[[ $port =~ ^[0-9]+$ ]]
cat > "$service" <<UNIT
[Unit]
Description=WTPN Rust ($name)
After=network-online.target
Wants=network-online.target
[Service]
Type=simple
User=$account
Group=$account
WorkingDirectory=$folder
ExecStart=$folder/$prefix
Restart=on-failure
RestartSec=5
TimeoutStopSec=45
UMask=0077
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=$folder/data $folder/web_runtime
[Install]
WantedBy=multi-user.target
UNIT
chmod 644 "$service"
systemctl daemon-reload
systemctl enable --now "$unit"
for _ in {1..60}; do
    pid=$(systemctl show -p MainPID --value "$unit")
    if [[ $pid =~ ^[1-9][0-9]*$ && $(readlink "/proc/$pid/exe" || :) == "$folder/$prefix" ]] &&
        systemctl is-active --quiet "$unit" && curl --noproxy '*' -fs --max-time 1 "http://127.0.0.1:$port/health" | grep -q '"ready":true'; then
        sleep 1
        [[ $(systemctl show -p MainPID --value "$unit") == "$pid" ]] || continue
        systemctl is-active --quiet "$unit"
        if [[ $action == web || $action == web-off ]]; then
            apply_proxy || { printf 'Ошибка настройки HTTPS, восстанавливаю экземпляр\n' >&2; false; }
        fi
        trap - ERR
        if [[ $mode == --apply-web || $action == restore-db || $action == upgrade ]]; then
            published=no
            for _ in {1..12}; do
                if runuser -u "$account" -- "./$prefix" --publish-menu; then
                    published=yes
                    break
                fi
                systemctl is-active --quiet "$unit" || break
                sleep 1
            done
            [[ $published == yes ]] || printf 'Проверьте кнопку меню Telegram. Попытку можно повторить командой --publish-menu\n' >&2
        fi
        if [[ $action == upgrade ]] && systemctl is-active --quiet "$unit"; then
            rotate_upgrade_snapshots || printf 'Не удалось очистить старые снимки обновлений.\n' >&2
        fi
        printf 'Служба %s запущена. Порт %s\n' "$unit" "$port"
        exit 0
    fi
    if [[ $(systemctl show -p NRestarts --value "$unit") -ge 2 ]]; then break; fi
    sleep 1
done
printf 'Проверка работоспособности не прошла\n' >&2
false
