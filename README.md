# Multi-Tournament Discord Bot

A fully-featured Discord tournament management system supporting multiple concurrent tournaments with cross-server statistics, attack tracking, base management, and automated Discord infrastructure.

## 🎯 Features

- **Multi-Tournament Support**: Multiple tournaments per server with complete data isolation
- **Automated Discord Infrastructure**: Auto-creates roles, channels, and categories
- **Attack & Base Tracking**: Two-attack system with validation and base submission
- **Live Scoreboards**: Real-time match scoring in results channels
- **Statistics & Leaderboards**: Comprehensive stats with cross-tournament views
- **Performance Optimized**: Caching system prevents API rate limits
- **Render Ready**: Built-in keepalive for Render free tier

## 🚀 Quick Start

### Prerequisites
- Python 3.10+
- PostgreSQL database (Supabase recommended)
- Discord bot token with intents: `members`, `message_content`
- Cloudinary account (optional)

### Installation

```bash
git clone https://github.com/Preet-Kotak/multi-tournament.git
cd multi-tournament
pip install -r requirements.txt
```

### Configuration

Create `.env` file:

```env
# Required
DISCORD_TOKEN=your_bot_token
DATABASE_URL=postgresql://user:pass@host:port/db
ADMIN_IDS=123456789,987654321  # Comma-separated
GUILD_ID=your_server_id  # Comma-separated for multiple servers

# Optional
CLOUDINARY_CLOUD_NAME=
CLOUDINARY_API_KEY=
CLOUDINARY_API_SECRET=

# Render Keepalive
PORT=8080
RENDER_URL=https://your-bot.onrender.com  # Fill after deployment
KEEPALIVE_INTERVAL=300

LOG_LEVEL=INFO
```

### Run

```bash
python -m bot.main
```

## 📋 Command Categories (52 Total)

- **Tournament Management** (11): Create, configure, manage tournaments
- **Team Management** (10): Team registration, approval, roster
- **Match Management** (6): Create, schedule, start, end matches
- **Attack & Base** (9): Log attacks, submit bases, reminders
- **Statistics** (9): District, team, player, tournament stats
- **Qualifier** (4): Qualifier score submission and leaderboards
- **Global Stats** (2): Cross-tournament player/team stats
- **Timezone** (3): Set timezone, view match times

## 🏗️ Architecture

### Database
- PostgreSQL with 15+ tables
- Multi-tournament schema with `tournament_id` FK everywhere
- Soft deletes with audit trails
- 4 SQL views for stats aggregation

### Permissions
- **Super Admin**: Create tournaments (database-backed)
- **Tournament Admin**: Manage matches, attacks, teams (per-tournament)
- **Team Leader**: Manage roster, submit bases
- **Participant**: View stats, participate in matches

### Caching
- Autocomplete: 30-60s TTL (reduces DB queries by 90%)
- User display names: 5min TTL (prevents Discord API spam)
- Background cleanup task every 5 minutes

### Discord Infrastructure
Auto-created per tournament:
- 4 Categories: Admin, Matches, Teams, Updates
- 2 Roles: Tournament Admin, Participant
- 5+ Channels: Logs, announcements, results, images, etc.

## 📦 Deployment

### Render

1. Connect GitHub repo to Render
2. Add environment variables
3. Set `RENDER_URL` after first deployment
4. Bot stays awake via HTTP keepalive

### Local Development

```bash
# No RENDER_URL needed
python -m bot.main
```

## 🛠️ Tech Stack

- **discord.py** - Discord API wrapper
- **asyncpg** - PostgreSQL async driver
- **Cloudinary** - Image hosting
- **aiohttp** - HTTP client for keepalive
- **pytz** - Timezone handling

## 📄 License

MIT

## 🤝 Contributing

Pull requests welcome. For major changes, open an issue first.

## 📞 Support

Open an issue on GitHub for bugs or feature requests.
