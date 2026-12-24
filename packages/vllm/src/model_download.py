import os
import sys

from huggingface_hub import snapshot_download


def main() -> int:
    repo_id = os.environ.get("COWABUNGA_REPO_ID") or os.environ.get("LFAI_REPO_ID")
    revision = (
        os.environ.get("COWABUNGA_REVISION")
        or os.environ.get("LFAI_REVISION")
        or "main"
    )
    target_dir = os.environ.get("COWABUNGA_MODEL_DIR", ".model")
    if not repo_id:
        print("COWABUNGA_REPO_ID (or LFAI_REPO_ID) must be set.", file=sys.stderr)
        return 1

    allow_env = os.environ.get("COWABUNGA_MODEL_ALLOW")
    allow_patterns = (
        [p.strip() for p in allow_env.split(",") if p.strip()] if allow_env else None
    )

    print(f"Downloading {repo_id}@{revision} into {target_dir}...")
    snapshot_download(
        repo_id=repo_id,
        local_dir=target_dir,
        revision=revision,
        allow_patterns=allow_patterns,
    )
    print("Download complete.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
