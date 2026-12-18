"""One installation-owned editable frontend and verified source archives."""
from __future__ import annotations

import io
import json
import re
import zipfile
from pathlib import Path

from web_tools.editor_files import read_regular, remove_regular, scan_sources, source_name, write_regular
from web_tools.package import MAX_BYTES, MAX_FILES, digest
from web_tools.paths import atomic_write, canonical, local_path, private_directory, publication_lock

STATE = 'source-template.json'


def inventory(files):
    return {name: {'sha256': digest(data), 'size': len(data)} for name, data in sorted(files.items())}


def fingerprint(files):
    return digest(canonical(inventory(files)))


def template(root):
    """Only frontend inputs are copied; dependencies and compiler stay outside."""
    web = Path(root) / 'web'
    files = {'src/' + name: data for name, data in scan_sources(web / 'src').items()}
    for name in ('manifest.json',):
        files[name] = read_regular(web, name)
    public = web / 'public'
    if public.exists():
        files.update({'public/' + name: data for name, data in scan_sources(public).items()})
    return files


def archive_bytes(files):
    """Deterministic contents, including an integrity inventory, without paths outside the tree."""
    output = io.BytesIO()
    with zipfile.ZipFile(output, 'w', compression=zipfile.ZIP_DEFLATED) as archive:
        for name, data in sorted({**files, '_sources.json': canonical(inventory(files))}.items()):
            info = zipfile.ZipInfo(name, (1980, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o100600 << 16
            archive.writestr(info, data)
    content = output.getvalue()
    if read_archive(content) != files:
        raise ValueError('source archive verification failed')
    return content


def read_archive(content):
    if len(content) > MAX_BYTES:
        raise ValueError('source archive exceeds resource limits')
    with zipfile.ZipFile(io.BytesIO(content)) as archive:
        entries = archive.infolist()
        names = [item.filename for item in entries]
        if (len(entries) > MAX_FILES + 1 or len(names) != len(set(names))
                or sum(item.file_size for item in entries) > MAX_BYTES + 4 * 1024 * 1024):
            raise ValueError('source archive has invalid inventory or size')
        files = {source_name(item.filename): archive.read(item) for item in entries
                 if item.filename != '_sources.json'}
        if json.loads(archive.read('_sources.json')) != inventory(files):
            raise ValueError('source archive integrity check failed')
        return files


def unchanged(root, files=None):
    root = Path(root)
    try:
        state = json.loads(read_regular(root / 'web_runtime', STATE))
    except (FileNotFoundError, ValueError):
        return False
    files = scan_sources(root / 'custom_web') if files is None else files
    return (isinstance(state, dict) and state.get('format_version') == 1 and state.get('template') == inventory(files))
