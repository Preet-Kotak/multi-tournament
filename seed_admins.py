import asyncio, asyncpg, os
from dotenv import load_dotenv
load_dotenv()

ADMIN_IDS = [
    1279092301825704038,
    678342626646163506,
    583976753542725632,
    1131862892841533460,
    592335477986557952,
    1384661102251737169,
    1529752975755444477,
    1526546850075639828,
]

async def run():
    conn = await asyncpg.connect(os.getenv("DATABASE_URL"), statement_cache_size=0)
    for uid in ADMIN_IDS:
        await conn.execute("INSERT INTO super_admins (user_id) VALUES ($1) ON CONFLICT DO NOTHING", uid)
        await conn.execute("INSERT INTO tournament_admins (tournament_id, user_id) VALUES (1, $1) ON CONFLICT DO NOTHING", uid)
    count = await conn.fetchval("SELECT COUNT(*) FROM super_admins")
    t_count = await conn.fetchval("SELECT COUNT(*) FROM tournament_admins")
    print(f"Done — {count} super admins, {t_count} tournament admins")
    await conn.close()

asyncio.run(run())
