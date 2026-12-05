"""
Shared constants for tournament system.
"""
import re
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
    """
    Auto-detect the district number from a base link.

    Base links contain URL-encoded colons (%3A). The district is the first
    digit of the 3rd %3A-separated segment, e.g.:
        something%3Asomething%3A5...  ->  district 5
    Returns None if the link doesn't match the expected shape.
    """
    parts = re.split(r"%3A", link, flags=re.IGNORECASE)
    if len(parts) >= 3:
        district_str = parts[2].strip()
        if district_str and district_str[0].isdigit():
            n = int(district_str[0])
            if 0 <= n <= 8:
                return n
    return None
