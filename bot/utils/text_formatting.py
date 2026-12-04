"""
Text formatting utilities for Discord display.
"""


def to_sans_serif_bold(text: str) -> str:
    """
    Convert text to Unicode sans-serif bold — used in embed text fields.
    Example: "Team Phoenix" -> "𝗧𝗲𝗮𝗺 𝗣𝗵𝗼𝗲𝗻𝗶𝘅"
    """
    result = []
    for char in text:
        if 'A' <= char <= 'Z':
            result.append(chr(0x1D5D4 + (ord(char) - ord('A'))))
        elif 'a' <= char <= 'z':
            result.append(chr(0x1D5EE + (ord(char) - ord('a'))))
        elif '0' <= char <= '9':
            result.append(chr(0x1D7EC + (ord(char) - ord('0'))))
        else:
            result.append(char)
    return ''.join(result)


def to_bold_serif(text: str) -> str:
    """
    Convert text to Unicode bold serif — used in channel and category names.
    Tighter spacing than fullwidth, survives Discord channel name sanitization.
    Example: "Phoenix-Squad-CC1" -> "𝐏𝐡𝐨𝐞𝐧𝐢𝐱-𝐒𝐪𝐮𝐚𝐝-𝐂𝐂𝟏"
    """
    result = []
    for char in text:
        if 'A' <= char <= 'Z':
            result.append(chr(0x1D400 + (ord(char) - ord('A'))))
        elif 'a' <= char <= 'z':
            result.append(chr(0x1D41A + (ord(char) - ord('a'))))
        elif '0' <= char <= '9':
            result.append(chr(0x1D7CE + (ord(char) - ord('0'))))
        else:
            result.append(char)
    return ''.join(result)
