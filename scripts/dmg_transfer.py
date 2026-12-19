"""Optional private transfer of a tested DMG. The key stays on the receiving machine."""

import argparse
import hashlib
from pathlib import Path

from nacl.exceptions import CryptoError
from nacl.public import PrivateKey, PublicKey, SealedBox

from evernook.models import MemoryFailure
from evernook.platform.paths import external, private_opener, provision_private_directory, verify_private_directory


def write_new(path: Path, body: bytes) -> None:
    with open(external(path), "xb", opener=private_opener) as stream:
        try:
            stream.write(body)
            stream.flush()
        except OSError:
            stream.close()
            path.unlink(missing_ok=True)
            raise


def main() -> None:
    parser = argparse.ArgumentParser()
    commands = parser.add_subparsers(required=True, dest="command")
    commands.add_parser("prepare").add_argument("directory", type=Path)
    seal = commands.add_parser("seal")
    seal.add_argument("image", type=Path)
    seal.add_argument("recipient", help="Hex public key returned by prepare")
    receive = commands.add_parser("receive")
    receive.add_argument("directory", type=Path)
    receive.add_argument("sealed", type=Path)
    receive.add_argument("expected", help="SHA-256 from the verified build log, not the download")
    receive.add_argument("destination", type=Path)
    args = parser.parse_args()
    if args.command == "seal":
        public = PublicKey(bytes.fromhex(args.recipient))
        contents = external(args.image).read_bytes()
        write_new(args.image.with_suffix(".dmg.sealed"), SealedBox(public).encrypt(contents))
        print(hashlib.sha256(contents).hexdigest())
        return
    folder = external(args.directory)
    key = folder / "recipient.key"
    if args.command == "prepare":
        provision_private_directory(folder)
        private = PrivateKey.generate()
        write_new(key, bytes(private))
        print(bytes(private.public_key).hex())
        return
    verify_private_directory(folder, extra_files=(key,))
    private = PrivateKey(key.read_bytes())
    image = SealedBox(private).decrypt(external(args.sealed).read_bytes())
    digest = hashlib.sha256(image).hexdigest()
    if digest != args.expected.lower():
        raise ValueError("unexpected_image_digest")
    write_new(args.destination, image)
    print(digest)


if __name__ == "__main__":
    try:
        main()
    except FileExistsError:
        raise SystemExit("new_directory_or_file_required") from None
    except (ValueError, CryptoError):
        raise SystemExit("invalid_key_image_or_digest") from None
    except (MemoryFailure, OSError):
        raise SystemExit("check_external_paths_and_permissions") from None
