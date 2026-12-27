# aria2 sidecar binary goes here

Download the official aria2 Windows 64-bit release, take `aria2c.exe` from
it, rename it to:

```
aria2c-x86_64-pc-windows-msvc.exe
```

and put it in this folder (`src-tauri/binaries/`).

Tauri bundles it next to `Flux.exe` because `tauri.conf.json` declares
`"externalBin": ["binaries/aria2c"]`. The binary is git-ignored on purpose:
it is not committed to the repo. Check aria2's license terms before
distributing Flux with it.
