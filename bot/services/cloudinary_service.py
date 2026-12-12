"""
Cloudinary Service

Handles image uploads to Cloudinary and URL storage.
"""

import logging
import asyncio
from typing import BinaryIO
import cloudinary
import cloudinary.uploader
from bot.config import CLOUDINARY_CLOUD_NAME, CLOUDINARY_API_KEY, CLOUDINARY_API_SECRET

log = logging.getLogger(__name__)


def init_cloudinary() -> bool:
    """Initialize Cloudinary with credentials."""
    if not all([CLOUDINARY_CLOUD_NAME, CLOUDINARY_API_KEY, CLOUDINARY_API_SECRET]):
        log.warning("⚠️ Cloudinary credentials not configured. Image uploads disabled.")
        return False
    
    cloudinary.config(
        cloud_name=CLOUDINARY_CLOUD_NAME,
        api_key=CLOUDINARY_API_KEY,
        api_secret=CLOUDINARY_API_SECRET
    )
    
    log.info("✅ Cloudinary initialized")
    return True


async def upload_image_to_cloudinary(file_path: str | BinaryIO, public_id: str, folder: str = "tournament-logos") -> str:
    """
    Upload an image to Cloudinary.
    
    Args:
        file_path: Local file path, URL or binary stream to upload
        public_id: Public ID for the image (e.g., "team-123-logo")
        folder: Cloudinary folder name
    
    Returns:
        str: Cloudinary URL
    """
    try:
        # cloudinary.uploader.upload is synchronous — run in thread to avoid blocking
        result = await asyncio.to_thread(
            cloudinary.uploader.upload,
            file_path,
            public_id=public_id,
            folder=folder,
            overwrite=True,
        )
        
        url = result.get('secure_url')
        log.info(f"✅ Uploaded to Cloudinary: {url}")
        return url
    
    except Exception as e:
        log.error(f"❌ Failed to upload to Cloudinary: {e}")
        raise
