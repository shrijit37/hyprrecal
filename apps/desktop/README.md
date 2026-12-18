# HyprRecal legacy desktop (Tauri + React)

This directory contains the earlier Tauri + React (shadcn/Kino) desktop
prototype. It is kept as reference and may contain in-progress user changes;
it is **not** the primary app and is not built or packaged by `scripts/`.

The shipped app lives in [`../desktop-native`](../desktop-native) — a
Rust-native Native Shell (NSH) GUI with an embedded daemon in a single binary.
New features go there, not here. If legacy UI code must be touched, keep using
shadcn components only (no additional component libraries).
