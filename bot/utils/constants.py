"""
Shared constants for tournament system.
"""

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

# Display name -> district number (reverse lookup)
DISTRICT_LOOKUP = {name: num for num, name in DISTRICT_NAMES.items()}


def resolve_district(value) -> int | None:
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
        if name.lower() == s:
            return num

    return None
