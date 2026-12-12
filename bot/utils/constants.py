"""
Shared constants for tournament system.
"""
import re
from urllib.parse import parse_qs, urlsplit
from typing import Optional

# District number -> display name (0-8)
DISTRICT_NAMES = {
    0: "Capital Peak",
    1: "Barbarian Camp",
    2: "Wizard Valley",
    3: "Balloon Lagoon",
    4: "Builder's Workshop",
    5: "Dragon Cliffs",
    6: "Golem Quarry",
    7: "Skeleton Park",
    8: "Goblin Mines",
}

# Reverse map: lowercase name -> district number
DISTRICT_LOOKUP: dict[str, int] = {name.lower(): num for num, name in DISTRICT_NAMES.items()}

# Qualifier districts (6 of 9)
QUALIFIER_DISTRICTS: list[str] = [
    "Capital Peak",
    "Wizard Valley",
    "Barbarian Camp",
    "Balloon Lagoon",
    "Dragon Cliffs",
    "Goblin Mines",
]


def resolve_district(value) -> Optional[int]:
    """
    Resolve a district input to its number.
    Accepts: number, name, 'District 3', case-insensitive.
    """
    if value is None:
        return None
    s = str(value).strip().lower()
    # Pure number
    try:
        n = int(s)
        if n in DISTRICT_NAMES:
            return n
    except ValueError:
        pass
    # 'District N'
    if s.startswith("district "):
        try:
            n = int(s.split(" ", 1)[1])
            if n in DISTRICT_NAMES:
                return n
        except ValueError:
            pass
    # Name lookup
    for name, num in DISTRICT_LOOKUP.items():
        if name == s:
            return num
    return None


def get_district_from_link(link: str) -> Optional[int]:
    """Accept both normal and URL-encoded Clan Capital share and deep links."""
    try:
        url = urlsplit(link)
    except ValueError:
        return None
    if url.scheme == "clashofclans":
        query = url.query or url.netloc
    elif url.scheme == "https" and url.hostname == "link.clashofclans.com":
        query = url.query
    else:
        return None
    params = parse_qs(query)
    ids = params.get("id", [])
    if params.get("action") != ["OpenLayout"] or len(ids) != 1:
        return None
    match = re.fullmatch(r"TH[0-9]+:CC:([0-8]):\S+", ids[0])
    return int(match[1]) if match else None
