"""Fetch the model and CPU runtime at build/package time using shared pins."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import json
from pathlib import Path
import platform
import tempfile
from urllib.request import urlopen
import zipfile


def transfer(source, destination, expected):
    digest = sha256()
    destination.parent.mkdir(parents=True, exist_ok=True)
    with destination.open("xb") as target:
        while block := source.read(1024 * 1024):
            digest.update(block)
            target.write(block)
    if digest.hexdigest() != expected:
        raise ValueError(f"Checksum mismatch for {destination.name}")


def download(url, destination, expected):
    with urlopen(url, timeout=60) as source:
        transfer(source, destination, expected)


def fetch(pins, output, target_platform):
    files = json.loads(pins.read_text())
    runtime = files["runtime"]["platforms"][target_platform]
    repository = files["model_repository"]
    revision = files["model_revision"]
    model_url = f"https://huggingface.co/{repository}/resolve/{revision}/"
    if output.exists():
        raise FileExistsError(output)
    with tempfile.TemporaryDirectory(dir=output.parent, prefix=".issue-embedding-") as temporary:
        staging = Path(temporary)
        model = staging / "payload"
        model.mkdir()
        archive = staging / "runtime.whl"
        with ThreadPoolExecutor(max_workers=4) as executor:
            downloads = [
                executor.submit(download, f"{model_url}{name}?download=true", model / name, digest)
                for name, digest in files["model_files"].items()
            ]
            license_info = files["model_license"]
            downloads.append(executor.submit(
                download, license_info["url"], model / "MODEL-LICENSE", license_info["sha256"]
            ))
            downloads.append(executor.submit(download, runtime["archive"], archive, runtime["archive_sha256"]))
            for task in downloads:
                task.result()
        with zipfile.ZipFile(archive) as wheel:
            for name, (member, digest) in runtime["files"].items():
                with wheel.open(member) as source:
                    transfer(source, model / name, digest)
        model.rename(output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pins", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--platform", default=f"{platform.system().lower()}-{platform.machine()}")
    args = parser.parse_args()
    fetch(args.pins, args.output, args.platform)
