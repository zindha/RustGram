import hashlib, pathlib, zipfile

root = pathlib.Path.cwd()
stage = root / "dist" / "RustGram"
zip_path = root / "dist" / "RustGram-portable.zip"

def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()

def sha256_file(p: pathlib.Path) -> str:
    h = hashlib.sha256()
    with p.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()

with zipfile.ZipFile(zip_path) as z:
    bad = z.testzip()
    print("zip CRC:", "OK" if bad is None else f"BAD entry {bad}")
    for name in z.namelist():
        entry_hash = sha256_bytes(z.read(name))
        staged = stage / name
        staged_hash = sha256_file(staged)
        print(f"{name}: zip==staged {entry_hash == staged_hash} {entry_hash[:16]}...")

target_exe = root / "src-tauri" / "target" / "release" / "rustgram.exe"
print("target exe == staged exe:", sha256_file(target_exe) == sha256_file(stage / "rustgram.exe"))
dll_src = root / ".ntgcalls" / "shared" / "lib" / "ntgcalls.dll"
print("ntgcalls.dll staged == source:", sha256_file(dll_src) == sha256_file(stage / "ntgcalls.dll"))
