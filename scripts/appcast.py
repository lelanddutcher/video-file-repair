"""Add one version to a Sparkle appcast (the update feed read by Sparkle and WinSparkle).

Usage (run with python3 -I):
  appcast.py --feed <in.xml|-> --out <out.xml> --version <v> --os macos|windows
             --url <download url> --signature <ed25519 base64> --length <bytes>
             [--min-system 11.0] [--installer-args "/P /R /UPDATE"] [--notes-url <url>]
             [--title <feed title>] [--link <project url>]

--feed - starts an empty feed. An item for the same version and os is replaced, so a re-run
of a release does not duplicate it. Items are kept newest first.
See docs/dev/releasing.md, "Updates".
"""
import argparse
import email.utils
import sys
import xml.etree.ElementTree as ET

SPARKLE = "http://www.andymatuschak.org/xml-namespaces/sparkle"
ET.register_namespace("sparkle", SPARKLE)
S = "{%s}" % SPARKLE


def vkey(v):
    out = []
    for part in v.replace("-", ".").split("."):
        out.append((0, int(part), "") if part.isdigit() else (1, 0, part))
    return out


def main():
    p = argparse.ArgumentParser()
    for a in ("--feed", "--out", "--version", "--os", "--url", "--signature", "--length"):
        p.add_argument(a, required=True)
    p.add_argument("--min-system")
    p.add_argument("--installer-args")
    p.add_argument("--notes-url")
    p.add_argument("--title", default="FootageFix updates")
    p.add_argument("--link", default="https://github.com/lelanddutcher/video-file-repair")
    a = p.parse_args()
    if a.os not in ("macos", "windows"):
        sys.exit("--os must be macos or windows")
    int(a.length)

    if a.feed == "-":
        rss = ET.Element("rss", {"version": "2.0"})
        ch = ET.SubElement(rss, "channel")
        ET.SubElement(ch, "title").text = a.title
        ET.SubElement(ch, "link").text = a.link
        ET.SubElement(ch, "description").text = "Updates for " + a.title.replace(" updates", "")
        ET.SubElement(ch, "language").text = "en"
    else:
        rss = ET.parse(a.feed).getroot()
        ch = rss.find("channel")

    for it in ch.findall("item"):
        enc = it.find("enclosure")
        ver = it.findtext(S + "version")
        if ver == a.version and enc is not None and enc.get(S + "os", "macos") == a.os:
            ch.remove(it)

    it = ET.Element("item")
    ET.SubElement(it, "title").text = "Version " + a.version
    ET.SubElement(it, "pubDate").text = email.utils.formatdate(usegmt=True)
    ET.SubElement(it, S + "version").text = a.version
    ET.SubElement(it, S + "shortVersionString").text = a.version
    if a.min_system:
        ET.SubElement(it, S + "minimumSystemVersion").text = a.min_system
    if a.notes_url:
        ET.SubElement(it, S + "releaseNotesLink").text = a.notes_url
    enc = {
        "url": a.url,
        "length": str(a.length),
        "type": "application/octet-stream",
        S + "os": a.os,
        S + "edSignature": a.signature,
    }
    if a.installer_args:
        enc[S + "installerArguments"] = a.installer_args
    ET.SubElement(it, "enclosure", enc)

    items = ch.findall("item") + [it]
    for old in ch.findall("item"):
        ch.remove(old)
    items.sort(key=lambda i: vkey(i.findtext(S + "version") or "0"), reverse=True)
    for i in items:
        ch.append(i)

    ET.indent(rss, "  ")
    ET.ElementTree(rss).write(a.out, encoding="utf-8", xml_declaration=True)
    with open(a.out, "a", encoding="utf-8") as f:
        f.write("\n")


if __name__ == "__main__":
    main()
