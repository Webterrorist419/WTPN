"""Exercise the in-memory launcher and removal in disposable fake service trees."""
import subprocess
import tempfile
from pathlib import Path


def main():
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp)
        units = base / "etc/systemd/system"
        units.mkdir(parents=True)
        (base / "run/systemd/system").mkdir(parents=True)
        tools = base / "bin"
        tools.mkdir()
        for name, script in {
            "systemctl": 'printf "%s\\n" "$*" >> "$LOG"; echo active',
            "getent": "exit 2",
            "nginx": "exit 0",
            "userdel": "exit 1",
        }.items():
            tool = tools / name
            tool.write_text("#!/bin/sh\n" + script + "\n")
            tool.chmod(0o755)
        for name in ["alpha", "beta"]:
            folder = base / "opt/wtpn" / name
            folder.mkdir(parents=True)
            (folder / "rust-config.json").write_text("{}")
            (units / f"wtpn-{name}.service").write_text(
                f"User=wtpn-{name}\nWorkingDirectory={folder}\nExecStart={folder}/wtpn\n")
        legacy = base / "opt/yadrenovpn/legacy"
        legacy.mkdir(parents=True)
        (units / "yadrenovpn-legacy.service").write_text(
            f"User=yadreno-legacy\nWorkingDirectory={legacy}/app\nExecStart={legacy}/venv/bin/python {legacy}/app/main.py\n")
        cert = units / "wtpn-cert-alpha.service"
        cert.write_text("# Managed by WTPN local manager: alpha\n")
        other = units / "wtpn-unmanaged.service"
        other.write_text("User=root\n")
        code = Path("install.sh").read_text().replace("[[ $EUID -eq 0 ]]", "true")
        for path in ("/etc/", "/opt/", "/run/", "/var/www/"):
            code = code.replace(path, tmp + path)
        log = base / "calls"
        env = dict(PATH=str(tools)+":/usr/bin:/bin", LOG=str(log), HOME=tmp)
        def run(inputs):
            return subprocess.run(["bash","-c",code], env=env, input=inputs, cwd=tmp,
                                  text=True, capture_output=True, check=True, timeout=10)
        # Exercise repository setup without changing the host package manager.
        repo_test = code.split("# END native HTTPS helpers")[0].replace("/var/backups", tmp+"/var/backups")
        (base/"etc/apt/sources.list.d").mkdir(parents=True)
        (base/"etc/apt/preferences.d").mkdir()
        (base/"etc/nginx").mkdir()
        main = base/"etc/nginx/nginx.conf"
        main.write_text("include sites-enabled/*;\n")
        repo_test += """
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
tls_mode=acme
curl(){ :; }
gpg(){
    if [[ $* == *--show-keys* ]]; then
        echo 'pub:::::::::'
        echo "fpr:::::::::$TEST_KEY:"
    else
        touch "$work/nginx.gpg"
    fi
}
apt-get(){
    echo "$*" >>"$LOG"
    if [[ $1 == -s ]]; then
        echo "Remv $TEST_REMOVE [1.0]"
    elif [[ $* == *nginx=1.99* ]]; then
        echo replacement > "$TEST_MAIN"
    fi
}
apt-cache(){
    echo "nginx | 1.0 | https://mirror.invalid/ubuntu noble"
    echo "nginx | 1.99 | $repo $codename/nginx amd64 Packages"
    echo "nginx | 1.98 | $repo $codename/nginx amd64 Packages"
}
dpkg-query(){ echo 1.0; }
nginx_official
"""
        for distro, release in [("debian","bookworm"),("ubuntu","noble")]:
            (base/"etc/os-release").write_text(f"ID={distro}\nVERSION_CODENAME={release}\n")
            for key, removal, ok in [("wrong","nginx-common",False),("valid","libnginx-mod-test",False),
                                     ("valid","nginx-common",True)]:
                log.write_text("")
                fingerprint = "8540A6F18833A80E9C1653A42FD21310B49F6B46" if key=="valid" else "BAD"
                result = subprocess.run(["bash","-c",repo_test], cwd=tmp, capture_output=True, text=True, timeout=10,
                    env=dict(env, TMPDIR=tmp, TEST_MAIN=str(main), TEST_REMOVE=removal, TEST_KEY=fingerprint))
                assert (result.returncode==0)==ok, result
                assert ("--force-confold nginx=1.99" in log.read_text())==ok
                assert main.read_text()=="include sites-enabled/*;\n"
            source = (base/"etc/apt/sources.list.d/wtpn-nginx.list").read_text()
            assert f"https://nginx.org/packages/mainline/{distro} {release} nginx" in source and "signed-by=" in source
        print("Signed upstream package selection, removal guard and nginx.conf preservation passed")
        # Exercise the actual menu without starting a bot or contacting an issuer.
        original = code
        menu_only = code = code[:code.index("run_action() {")] + """
run_action(){
    printf 'ACTION %s\\n' "$*"
    if [[ $1 == install ]]; then grep -o '"language":"[a-zA-Z-]*"' "$4"; fi
}
""" + code[code.index("instance_service() {"):]
        setup = run("1\n1\nnewbot\n\nru\n123\n\n123:test\nen.example.org\n\n192.0.2.1\n2001:db8::1\nadmin@example.org\nДА\n2\n0\n")
        assert "ACTION web wtpn/newbot en.example.org acme admin@example.org --accept-tos 192.0.2.1 2001:db8::1" in setup.stdout, setup
        free = run("1\n2\nqa\n\nru\n123\n\n321:qa\n\n2\n0\n")
        assert "ACTION install free-qa" in free.stdout
        for edition in ("1", "2"):
            english = run(f"1\n{edition}\nenglish\n\nen\n123\n\n321:qa\n\n0\n")
            assert '"language":"en"' in english.stdout
        # Pasted input may include a non-ASCII hyphen, invisible padding or CR.
        def install(edition, typed):
            return run(f"1\n{edition}\n{typed}\n\nru\n123\n\n321:qa\n\n2\n0\n").stdout
        for locale in ("C", "C.UTF-8"):
            env["LC_ALL"] = locale
            for typed in ("ru-bot", "ru\u2011bot", "\ufeffru\u2013bot\u00a0", "ru\u2212bot\r", " ru-bot\u200b "):
                assert "ACTION install free-ru-bot " in install(2, typed)
                assert "ACTION install ru-bot " in install(1, typed)
        env.pop("LC_ALL")
        for edition, limit in ((1, 21), (2, 16)):
            prefix = "free-" if edition == 2 else ""
            for invalid in ("", "  ", "../bad", "ru bot", "ru/bot", "я", "x" * (limit + 1)):
                retry = install(edition, invalid + "\nru-bot")
                assert f"ACTION install {prefix}ru-bot " in retry
                assert retry.count("ACTION install ") == 1
            assert f"ACTION install {prefix}{'x' * limit} " in install(edition, "x" * limit)
        assert "ACTION install" not in run("1\n2\n../bad\n0\n0\n").stdout
        # The same name must be selectable and forwarded unchanged on upgrade.
        folder = base / "opt/wtpn/free-ru-bot"
        folder.mkdir()
        config = folder / "rust-config.json"
        config.write_text('{"edition":"free"}')
        unit = units / "wtpn-free-ru-bot.service"
        unit.write_text(f"User=wtpn-free-ru-bot\nWorkingDirectory={folder}\nExecStart={folder}/wtpn\n")
        assert "ACTION upgrade wtpn/free-ru-bot " in run("9\n3\n\n0\n").stdout
        code = original
        assert "free-ru-bot" in run("5\n3\n0\n").stdout
        assert "restart wtpn-free-ru-bot.service" in log.read_text()
        unit.unlink()
        config.unlink()
        folder.rmdir()
        print("FREE and commercial names, pasted separators, retry, limits, restart and upgrade passed")
        code = menu_only
        change = run("7\n1\nen.example.org\n2\n-\n2001:db8::2\n/fullchain.pem\n/key.pem\n0\n")
        assert "ACTION web wtpn/alpha en.example.org pem /fullchain.pem /key.pem - 2001:db8::2" in change.stdout, change
        assert "ACTION web" not in run("7\n1\n\n0\n").stdout
        repair = run("7\n1\nen.example.org\n1\n\n-\nadmin@example.org\nДА\n0\n")
        assert "ACTION web wtpn/alpha en.example.org acme admin@example.org --accept-tos * -" in repair.stdout
        assert "ACTION web" not in run("7\n1\nen.example.org\n3\n0\n0\n").stdout
        assert "ACTION web wtpn/alpha en.example.org external" in run("7\n1\nen.example.org\n3\nДА\n0\n").stdout
        (base/"opt/wtpn/alpha/rust-config.json").write_text('{"web_origin":"https://en.example.org"}')
        assert "нет конфига nginx WTPN" in run("0\n").stdout
        assert "ACTION web" not in run("7\n1\nen.example.org\n\n\n-\nadmin@example.org\nнет\n0\n").stdout
        print("Website IP prompts on install and reconfiguration passed")
        code = original
        result = run("5\n2\n12\n1\nwrong\n13\nno\n0\n")
        assert " 1. alpha" in result.stdout and " 2. beta" in result.stdout
        assert " 3. legacy" in result.stdout
        assert "cert-alpha" not in result.stdout and "unmanaged" not in result.stdout
        assert "restart wtpn-beta.service" in log.read_text()
        assert "disable" not in log.read_text()
        result = run("12\n1\nalpha\n0\n")
        assert "Удалён экземпляр alpha" in result.stdout, result.stderr
        assert not cert.exists() and not (base / "opt/wtpn/alpha").exists()
        assert (base / "opt/wtpn/beta/rust-config.json").is_file()
        result = run("13\nУДАЛИТЬ ВСЕ\n0\n")
        assert "Нет установленных ботов" in result.stdout and other.is_file()
        assert not legacy.exists()
        assert not (base / "opt/wtpn/beta").exists() and not list(base.glob("*.sh"))
        # Older installations may still have the original metadata but a
        # different launch command, or no unit after a restore.
        def instance(prefix, name, extra=""):
            folder = base / "opt" / prefix / name
            folder.mkdir(parents=True)
            account = "wtpn" if prefix == "wtpn" else "yadreno"
            (units / f"{prefix}-{name}.service").write_text(
                f"User={account}-{name}\nWorkingDirectory={folder}\nExecStart={folder}/{prefix}{extra}\n")
            return folder

        first = instance("wtpn", "same")
        second = instance("yadrenovpn", "same")
        long_name = "z" * 24
        instance("yadrenovpn", long_name)
        custom = instance("wtpn", "flags", " --offline")
        (custom / "rust-config.json").write_text("{}")
        restored = base / "opt/wtpn/restored"
        restored.mkdir()
        (restored / "rust-config.json").write_text("{}")
        old = base / "opt/yadrenovpn/older"
        old.mkdir()
        (old / "instance.json").write_text("{}")
        (units / "yadrenovpn-older.service").write_text(
            f"User=yadreno-older\nWorkingDirectory={old}/app\nExecStart={old}/venv/bin/python {old}/app/qa_web.py\n")
        db_only = base / "opt/wtpn/database/data"
        db_only.mkdir(parents=True)
        (db_only / "vpn_bot.db").touch()
        (base / "opt/wtpn/ignored").mkdir()
        (base / "opt/wtpn/linked").symlink_to(first)
        listing = subprocess.run(["bash","-c",code,"wtpn","list"],env=env,cwd=tmp,
                                 text=True,capture_output=True,check=True,timeout=10).stdout
        for index, name in enumerate(["database","flags","restored","same","older","same",long_name],1):
            assert f" {index}. {name} · " in listing, listing
        assert "ignored" not in listing and "linked" not in listing
        assert "нет локального файла службы" in listing and "нестандартная служба" in listing
        assert "4. same · wtpn" in listing and "6. same · yadrenovpn" in listing
        assert "Удаление отключено" in run("12\n2\n0\n").stdout
        result = run("2\n5\n6\n5\n7\n12\n4\nsame\n0\n")
        assert "restart yadrenovpn-same.service" in log.read_text()
        assert f"restart yadrenovpn-{long_name}.service" in log.read_text()
        assert not first.exists() and second.is_dir(), result.stderr
        run("13\nУДАЛИТЬ ВСЕ\n0\n")
        assert not second.exists() and other.is_file()
        assert all(path.is_dir() for path in [custom,restored,old,db_only])
        print("Discovery from disk, nonstandard services, legacy names and duplicate selection passed")
        print("In-memory menu, selection, cancellation, single and full removal passed")


if __name__ == "__main__":
    main()
