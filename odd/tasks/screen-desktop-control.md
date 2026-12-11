# Screen desktop control

Let an agent see and drive the user's whole desktop (vision, mouse, keyboard), like Gentle Dot's computer control, by extending `gentle-screen` with an explicit, granted desktop-control mode. Outside that mode `gentle-screen` keeps its current rule (input only reaches apps it launched, `gentle_core::screen::may_drive`).
Platforms: Linux, macOS and Windows. Reference implementation: Gentleman-Programming/gentle-dot `apps/desktop/src-tauri/src/computer/` (macOS and Windows only).

## Specs

- S1 (user, L1): "que el agente pueda usar y controlar mi PC dandole vision, uso del raton, teclado, etc." The agent can screenshot the screen and send pointer and keyboard input to any app the user runs, not only apps `gentle-screen launch` started.
- S2 (user, L3): "Extender gentle-screen con un modo escritorio con permiso" — "Recomendado: reutiliza los backends de Linux, macOS y Windows; fuera del modo, la regla actual sigue igual." Desktop control is a mode of `gentle-screen`, not a second system; without the mode the `may_drive` rule is unchanged.
- S3 (user, L2): platforms "Linux, macOS y Windows". "puedo probar en windows y en linux."
- S4 (user, L2): "Permiso por sesión + Stop/pánico" — "Imprescindible: el control caduca y se corta al instante." The user grants the mode in the app; the grant expires; Stop and a panic shortcut end it at once.
- S5 (user, L2): "Lista de apps bloqueadas" — "Gestores de contraseñas, la propia app, ajustes del sistema."
- S6 (user, L2): "Confirmar acciones de riesgo" — "Diálogo nativo antes de enviar, pagar, borrar…"
- S7 (user, L2): "Indicador visual en pantalla" — "Aviso visible mientras el agente controla el PC."
- S9 (user, L6): "30 minutos, renovable a mano" — the grant lasts 30 minutes; when it expires the user grants it again.
- S10 (user, L6): Wayland without XWayland: "Rechazar el modo con un mensaje claro".
- S11 (user, L6): full-screen screenshots: "No, solo la entrada lo requiere" — screenshots stay ungated; only input needs the grant.
- S12 (user, L6): yolo: "Sí, durante 1 hora" — "Como gentle-dot; Stop y pánico siguen funcionando." A switch that skips risky-action confirmations for 1 hour.
- S13 (agent default, L6): an unreadable target element counts as risky (confirm); the blocklist is fixed (not user-editable) and includes Linux entries.
- S8 (user, L2, L10): no upstream issue until the doubts were resolved; then "si que se puede abrir el issue y cuando terminemos ya lo referenciamos en la PR" — issue #1030 opened; the PR references it (`Closes #1030`).
- S14 (user, L10): use case "poder depurar una aplicacion de escritorio que podamos estar desarrollando" — desktop mode covers an app under development the user, an IDE or a debugger started, and flows across other apps.

## Tasks

- T1 [S1-S7] Explore: map `features/screen` (cli, linux, macos, windows), the `screen` tool, how the app hosts dialogs/shortcuts, and gentle-dot's session/blocklist/risk/glow modules; produce the design (grant state owner, IPC between `gentle-screen` CLI and the running app, risk detection per OS). Route: gentle-ai-explore. Commit: —
- T2 [S2,S4,S9,S12] Pure rules in `gentle-core`: desktop-control session (grant, expiry, epoch, stop) and the drive decision (`may_drive` or granted mode). Route: inline, test-first. Commit: a8c66148 (done)
- T3 [S5] Blocklist per OS in `gentle-core`, with tests. Route: inline, test-first. Commit: 97b46e45 (done)
- T4 [S6] Risky-action rules in `gentle-core` and the native confirmation in the app. Route: TBD after T1. Commit: c292dd9e (core rules; readers and dialog pending)
- T5 [S4,S7] App UI: grant dialog, Stop, panic shortcut, on-screen indicator; locale keys en/es. Route: TBD after T1. Commit: —
- T6 [S1,S3] Wire the mode into `gentle-screen` ops (CLI, `screen` tool, agent instructions, help, docs) on Linux, macOS and Windows. Route: TBD after T1. Commit: —
- T7 [S1-S7] Independent verification (high risk: security). Route: gentle-ai-verify. Commit: —

## Log

- L1 (user): "Me gustaria implementar el control del PC como tiene gentle-dot, es decir, que el agente pueda usar y controlar mi PC dandole vision, uso del raton, teclado, etc. Puedes mirar el repo de gentle-dot y tambien puedes mirar en el origen de este fork si hay algun tipo de implementacion de ello para no pisarnos."
- L2 (user): approach question: "necesito saber 2 cosas. 1 - si el repo de upstream ya tiene un issue o pr para implementar esta funcionalidad. 2 - cual es esa contradiccion a la que te refieres. en cuanto a que tipo de sesion vamos a soportar, todas, no solo linux. puedo probar en windows y en linux." Upstream: "de momento, hasta que no esten resueltas mis dudas, no vamos a crear un issue." Platforms: "Linux, macOS y Windows". Safeguards: "Permiso por sesión + Stop/pánico, Lista de apps bloqueadas, Confirmar acciones de riesgo, Indicador visual en pantalla".
- L3 (user): selected "Extender gentle-screen con un modo escritorio con permiso".
- L5 (evidence, T1 explorer): `gentle-screen` runs in-process without the app; `may_drive` enforced only at `features/screen/cli.rs:101-111` (and Quit at 71-77); screenshots ungated; launched pids in unsigned `<data>/screen/launched.json`. Design (A): add `Incoming::Screen` to the loopback instance IPC (`platform/instance.rs`); the grant lives only in app memory, set only from the UI; every desktop-mode op asks the app (epoch/expiry/blocklist/risk) before the CLI sends input; no app running => desktop mode refused, `may_drive` unchanged. Gaps: no global hotkey, no overlay window, no accessibility readers (AT-SPI/AX/UIA), `Window` lacks app identity (bundle id / exe / WM_CLASS). Linux XTEST needs X11/XWayland.
- L6 (user): "30 minutos, renovable a mano"; Wayland: "Rechazar el modo con un mensaje claro"; screenshots: "No, solo la entrada lo requiere"; yolo: "Sí, durante 1 hora". Agent defaults stated and not objected: fail-closed risk reading, fixed blocklist with Linux entries.
- L7 (decision): the blocklist applies to `Access::Desktop` only; apps `gentle-screen launch` started keep today's rule unchanged (S2), so launching a blocked app and driving it stays as upstream has it — follow-up for upstream discussion. Slice boundary: T2+T3 (a8c66148, 97b46e45) are the first reviewable slice.
- L8 (evidence): native review review-ffed8e94f7d993be approved T2+T3 with advisories; fixed R3-001 (epoch on renewal after lapse), R1-001 (keyring prompts), R3-003 in 66e01d5b. Deferred to T6: R1-002/R3-002 (one core decision combining access + blocklist), R1-003 (normalize Windows `.exe`/paths in ids). T4 core: neutral roles, structured `Risk`, fail-closed `Unreadable`; no `drag`/`intent` (gentle-screen has neither).
- L9 (evidence, integration explorer): plan of commits: (1) core `decide` (access+blocklist, R1-002) and epoch recheck, IPC `Incoming::Screen` in `platform/instance.rs` + arm in `app/mod.rs`; (2) app-wide `DesktopControl` global with `Session` and 1 s expire loop in `features/screen_desktop/`; (3) CLI gate in `features/screen/cli.rs` (authorize before input, `still` epoch check per chord; any IPC error => refused); (4) grant/Stop/confirm UI via `open_alert_dialog` after raising the window, yolo switch, locales `screen.desktop.*`; (5) indicator `WindowKind::PopUp`; (6a-c) panic hotkey per OS (X11 grab_key, Windows RegisterHotKey, macOS Carbon); (7a-c) identity + accessibility readers per OS (AT-SPI, AX, UIA), `Cargo.toml` prep commit first; (8) Wayland-only refusal; (9) tool, instructions, docs. Risk readers run in the CLI and send `Risk` to the app. Unverified: always-on-top/focus behaviour per OS, atspi/zbus feature match.
- L10 (user): "ahora que tenemos resueltas las dudas y sabemos que nadie esta trabajando en algo asi si que se puede abrir el issue y cuando terminemos ya lo referenciamos en la PR." Also: "la idea, ademas de poder controlar el equipo para cualquier necesidad, tambien es el poder depurar una aplicacion de escritorio que podamos estar desarrollando". Published https://github.com/Gentleman-Programming/gentle-shell-gpui/issues/1030 and commented `/take`; the `enhancement` label did not apply (no label shown after creation).
- L4 (evidence): no upstream issue or PR covers desktop control (searched open/closed/merged). Related open work on the same files: issues #974, #992; PRs #975, #994 (Windows/WSL fixes). The `may_drive` rule comes from commit 51da3a86 (Ismael Osuna, 2026-11-21).
