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
        print("In-memory menu, selection, cancellation, single and full removal passed")


if __name__ == "__main__":
    main()
