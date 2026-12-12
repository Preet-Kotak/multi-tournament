"""Async Helper Partner API client. Never expose credentials or raw partner errors in Discord."""
import asyncio
import io
from urllib.parse import quote

import aiohttp
from PIL import Image


class HelperError(Exception):
    def __init__(self, message, *, transient=False, existing_id=None):
        super().__init__(message)
        self.transient = transient
        self.existing_id = existing_id


def _verify_png(data):
    try:
        with Image.open(io.BytesIO(data), formats=["PNG"]) as image:
            image.verify()
    except (OSError, SyntaxError, ValueError, Image.DecompressionBombError) as exc:
        raise HelperError("Helper returned an invalid screenshot.") from exc


class HelperAPI:
    def __init__(self, base_url, key):
        self.base_url = base_url.rstrip("/")
        self.key = key
        self.session = None

    async def close(self):
        if self.session:
            await self.session.close()

    async def _request(self, method, path, *, body=None, image=False):
        if self.session is None:
            self.session = aiohttp.ClientSession(
                headers={"X-Api-Key": self.key}, timeout=aiohttp.ClientTimeout(total=30)
            )
        try:
            async with self.session.request(
                method, self.base_url + path, json=body, allow_redirects=False
            ) as response:
                code = response.status
                if image and code == 200:
                    if response.content_type != "image/png":
                        raise HelperError("Helper returned an unexpected image format.")
                    data = await response.read()
                    await asyncio.to_thread(_verify_png, data)
                    return data
                if code == 400:
                    raise HelperError("Helper rejected this layout. Try a fresh Clan Capital link.")
                if code in (401, 403):
                    raise HelperError("Helper access is unavailable. Please contact an admin.")
                if code == 404:
                    raise HelperError("The helper job or its image is no longer available.")
                if code >= 500 or code == 429:
                    raise HelperError("Helper is temporarily unavailable. Please retry later.", transient=True)
                data = await response.json(content_type=None)
                if not isinstance(data, dict):
                    raise HelperError("Unexpected response from Helper.")
                if code == 409:
                    raise HelperError("Helper is busy or this layout is already being processed.",
                                      existing_id=data.get("existing_job_id"))
                if code not in (200, 201) or not data.get("id") or not data.get("status"):
                    raise HelperError("Unexpected job response from Helper.")
                return data
        except (aiohttp.ClientError, asyncio.TimeoutError, ValueError) as exc:
            raise HelperError("Could not reach Helper. Please retry later.", transient=True) from exc

    async def create_job(self, kind, payload, requested_by):
        return await self._request("POST", "/v1/jobs", body={
            "type": kind, "payload": payload, "requested_by": str(requested_by),
        })

    async def get_job(self, job_id):
        return await self._request("GET", f"/v1/jobs/{quote(job_id, safe='')}")

    async def get_image(self, job_id):
        return await self._request("GET", f"/v1/jobs/{quote(job_id, safe='')}/image", image=True)

    async def cancel_job(self, job_id):
        return await self._request("POST", f"/v1/jobs/{quote(job_id, safe='')}/cancel")
