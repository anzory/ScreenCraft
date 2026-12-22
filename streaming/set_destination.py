"""Store the full publishing URL in the system keyring, outside settings and MCP."""
import argparse
import getpass
from urllib.parse import urlsplit
import keyring

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("mode", choices=["rtmps", "rtmp", "srt"])
parser.add_argument("profile")
args = parser.parse_args()
url = getpass.getpass("Full destination URL including any key (hidden): ").strip()
if urlsplit(url).scheme != args.mode or not urlsplit(url).hostname or any(c.isspace() for c in url):
    parser.error("Provide a complete URL matching the profile protocol")
if args.mode == "srt":
    target = urlsplit(url)
    if target.username is not None or not target.port or target.path or target.query or target.fragment:
        parser.error("Use a public SRT destination of the form srt://host:port")
keyring.set_password("ScreenCraft.stream." + args.mode, args.profile, url)
print("Saved destination for", args.profile)
