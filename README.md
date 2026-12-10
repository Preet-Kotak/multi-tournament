# Multi-Tournament Discord Bot (Rust v2.1)

A complete **100% Rust** implementation for Clash of Clans Clan Capital tournaments supporting both **Offensive (Normal)** and **Defensive** tournament modes, engineered for **Render Free Tier**.

## Key Features

- **Dual Tournament Modes (`offensive` & `defensive`)**: Fully configurable per tournament via `/tournament configure`, `/tournament set-rules`, `/tournament set-districts`, `/tournament set-windows`, `/match set-order`, and `/tournament clone`. Zero hardcoded district orders, hit counts, deadlines, or availability hours.
- **Defensive Mode Rule Engine**:
  - **Dual-Track Qualifiers**: Attacking Qualifier (Top 5, highest score, timed Phase 1 `15m` WV+Peak & Phase 2 `25m` BL/GQ/SP/GM with private admin base notes & anti-leak warnings) & Defending Qualifier (Top 3, lowest score conceded on BC/BW/DC), plus `/qualifier queue` organizer claim buttons.
  - **District Bans**: Direct team-leader `/match ban` command (with context auto-detection), interactive team-channel menus, optional `blind_bans` mode, consecutive-match repeat prevention, and automatic no-ban enforcement in Finals stages.
  - **Deadlines, Proposals, Attack Order & T-10m Dispatch**: Natural timezone input (`IST`, `EST`, `Asia/Kolkata`, DST-aware) + mutual availability window grids, interactive `/match propose` (`Opponent Accept` -> `Admin Confirm & Schedule`), automated `T-10m` screenshot-only delivery preserving native image formats, missed-dispatch admin alerts, live **Next Target** scoreboard tracker, and Quick Score Pad modal.
  - **3-Hit Peak, 6-Hit Cap & Penalties**: Customizable per-district hit counts (`Peak:3, BC:2`), 3rd Peak hit exemption, disconnect 2★ cap + `-0.025` penalty, optional auto-chained prep timers, player self-report modal -> `#admin-log` 1-click actions, and fixed-point thousandths scoring.
- **2-Phase Registration & Team Base Vault**: Phase 1 submit + Phase 2 admin approval with actionable Discord role/permission hints, `/team edit` + `/team set-role`, `/base submit-bulk` modal, and `/base save-vault` + `/base reuse`.
- **Zero-Typing 8-Team Double Elimination Bracket**: `/tournament seed-bracket`, `/tournament advance-bracket`, completion buttons, and pure-Rust bracket diagram PNG rendering.
- **Stateless Persistent Components & Exports**: Pagination, global player/team per-district stats switchers, and `/stats export` (`.csv` / `.json`).
- **Render Free Tier Ready**: Pure-Rust `rustls` TLS (`sqlx` + `reqwest` + `serenity`), embedded `Roboto` fonts (`image` + `ab_glyph`), bounded `moka` caches, command-tree hash skip-sync, Postgres advisory lock on scheduler ticks, and `/health` + `/ready` + `/metrics` endpoints.

## Quick Start

```bash
cp .env.example .env
# Fill DISCORD_TOKEN, DATABASE_URL, ADMIN_IDS (and optional GUILD_ID / Cloudinary / RENDER_URL)
cargo run --release
```

## Render Deployment

1. Push repository to GitHub and create a Render **Web Service** using `render.yaml` / `Dockerfile` (Free Plan).
2. Add environment variables from `.env.example`.
3. Optionally point a free external uptime monitor (e.g. UptimeRobot) to `https://<your-app>.onrender.com/health` every 5–10 minutes to prevent 15-minute Render Free Tier sleep during active tournament windows.
