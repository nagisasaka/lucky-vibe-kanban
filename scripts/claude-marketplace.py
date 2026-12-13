#!/usr/bin/env python3
"""Sync the LVK Skill snapshots or check all client distributions offline."""
import argparse

from skill_distribution import ROOT, SNAPSHOTS, SOURCE, read_files, validate


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--sync", action="store_true", help="Refresh the committed Skill snapshot from its canonical source")
    mode.add_argument("--check", action="store_true", help="Validate distribution contents and canonical equality")
    parser.add_argument("--ref", help="Check an immutable Git tree (HEAD or a tree ID), not working files")
    args = parser.parse_args()
    if args.sync and args.ref:
        parser.error("--ref is only valid with --check")
    files = read_files(args.ref)
    if args.sync:
        # Validate everything before changing the generated snapshots.
        expected = {name: files[SOURCE] for name in SNAPSHOTS}
        validate({**files, **expected})
        for name, body in expected.items():
            target = ROOT / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(body)
        files = read_files()
    version = validate(files)
    print(f"LVK Skill {version} valid for Claude, OpenAI and portable plugins; ref={args.ref or 'working tree'}")


if __name__ == "__main__":
    main()
