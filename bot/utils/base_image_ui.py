"""Presentation for /submit-base. Keep Discord interaction state out of durable jobs."""
import time

import discord

from bot.utils.constants import DISTRICT_NAMES


def submission_embed(sub, state, *, detail="", eta=None, result=None):
    title, color = {
        'queued': ('Capturing Scout View Image', discord.Color.blurple()),
        'running': ('Capturing Scout View Image', discord.Color.blurple()),
        'waiting': ('Checking screenshot progress', discord.Color.blurple()),
        'saved': ('Base submission successful.', discord.Color.green()),
        'failed': ('Screenshot unavailable', discord.Color.red()),
        'closed': ('Request closed', discord.Color.orange()),
        'confirm': ('Replace this submission?', discord.Color.orange()),
    }[state]
    district = DISTRICT_NAMES[sub['district']]
    if state == 'saved' and result['banned']:
        detail = "⚠️ This district is banned and will not be attacked."
        color = discord.Color.orange()
    elif state in ('queued', 'running', 'waiting'):
        detail = detail or ("Waiting for a device…" if state == 'queued' else "Opening layout…")
        if eta and eta > time.time():
            detail += f"\nEstimated completion <t:{int(eta)}:R>"
        detail += "\nYou can submit other districts while you wait."
    elif state == 'failed':
        detail += "\nAny saved base is unchanged. Please try again or use `/submit-base` with a screenshot of your own."
    description = f"**{district}** · {sub['team_name']} · Match #{sub['match_id']}"
    if detail:
        description += f"\n\n{detail}"
    embed = discord.Embed(title=title, color=color, description=description)
    if result:
        embed.set_image(url=result['url'])
    return embed


class SubmissionView(discord.ui.View):
    def __init__(self, user_id, *, confirm=None, retry=None, cancel=None):
        super().__init__(timeout=60 if confirm else 840)
        self.user_id = user_id
        if confirm:
            self.add_action("Yes, replace", discord.ButtonStyle.danger, confirm)
        if retry:
            self.add_action("Retry", discord.ButtonStyle.primary, retry)
        if cancel:
            self.add_action("Cancel request", discord.ButtonStyle.danger, cancel)
        else:
            self.add_action("Cancel", discord.ButtonStyle.secondary, self.dismiss)

    async def interaction_check(self, interaction):
        if interaction.user.id == self.user_id:
            return True
        await interaction.response.send_message("Only the submitter can do this.", ephemeral=True)
        return False

    async def dismiss(self, interaction):
        await interaction.edit_original_response(content="No changes made.", embed=None, view=None)

    def add_action(self, label, style, action):
        button = discord.ui.Button(label=label, style=style)

        async def clicked(interaction):
            self.stop()
            await interaction.response.defer()
            await action(interaction)

        button.callback = clicked
        self.add_item(button)
