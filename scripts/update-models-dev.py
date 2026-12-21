#!/usr/bin/env python3
"""Refresh the bundled models.dev provider metadata seed.

The app embeds a trimmed, gzip-compressed snapshot of https://models.dev data
(MIT licensed, see apps/desktop-native/assets/models_dev.LICENSE) so provider
and model metadata work offline. At runtime the Settings page can refresh the
catalog and individual provider shards from models.dev into the data directory.

Usage:
    python3 scripts/update-models-dev.py
    python3 scripts/update-models-dev.py --api-json /tmp/models-dev-v2-api.json \
        --index-json /tmp/models-dev-index.json
"""

from __future__ import annotations

import argparse
import gzip
import json
from pathlib import Path
from urllib.request import Request, urlopen

API_URL = "https://models.dev/experimental/v2.0/api.json"
INDEX_URL = "https://models.dev/experimental/v2.0/index.json"
OUTPUT = (
    Path(__file__).resolve().parent.parent
    / "apps/desktop-native/assets/models_dev_seed.jsonl.gz"
)

# Mirrors the wire formats supported by src/daemon/models_dev.rs.
OPENAI_CHAT_SDKS = {
    "",
    "@ai-sdk/openai-compatible",
    "@ai-sdk/openai",
    "@openrouter/ai-sdk-provider",
    "@ai-sdk/deepinfra",
    "@ai-sdk/groq",
    "@ai-sdk/xai",
    "@ai-sdk/togetherai",
    "@ai-sdk/mistral",
    "@ai-sdk/cerebras",
    "@ai-sdk/perplexity",
    "@ai-sdk/gateway",
    "@aihubmix/ai-sdk-provider",
    "venice-ai-sdk-provider",
    "@qvac/ai-sdk-provider",
    "@saladtechnologies-oss/ai-sdk-provider",
    "merge-gateway-ai-sdk-provider",
    "@ai-sdk/azure",
}
EMBEDDING_SDKS = {
    "@ai-sdk/openai-compatible",
    "@ai-sdk/openai",
    "@openrouter/ai-sdk-provider",
    "@ai-sdk/deepinfra",
    "@ai-sdk/mistral",
    "@ai-sdk/azure",
}
MULTI_ENV_PROVIDERS = {"google", "azure"}


def sdk(endpoint: dict) -> str:
    return str(((endpoint.get("sdk") or {}).get("aisdk") or "")).strip()


def keep_endpoint(provider_id: str, key: str, endpoint: dict) -> bool:
    base_url = str(endpoint.get("base_url") or "").strip()
    if not base_url:
        return False
    if key == "chat-completions":
        return sdk(endpoint) in OPENAI_CHAT_SDKS
    if key == "messages":
        return sdk(endpoint) == "@ai-sdk/anthropic"
    if key == "generate-content":
        return sdk(endpoint) == "@ai-sdk/google"
    if key == "embeddings":
        return sdk(endpoint) in EMBEDDING_SDKS
    if key == "ocr":
        return base_url.rstrip("/").startswith(
            "https://api.mistral.ai/"
        ) and not endpoint.get("path")
    return False


def load_json(url: str, path: str | None) -> dict:
    if path:
        return json.loads(Path(path).read_text())
    request = Request(
        url, headers={"Accept": "application/json", "User-Agent": "hyprrecal-metadata"}
    )
    with urlopen(request, timeout=60) as response:
        return json.load(response)


def trim_provider(provider_id: str, provider: dict) -> dict | None:
    env = [str(item) for item in (provider.get("env") or []) if str(item).strip()]
    if not env:
        return None
    if len(env) != 1 and provider_id not in MULTI_ENV_PROVIDERS:
        return None
    models: dict[str, dict] = {}
    for model_id, model in sorted((provider.get("models") or {}).items()):
        kind = model.get("type")
        if kind not in ("chat", "embedding"):
            continue
        api = {
            key: endpoint
            for key, endpoint in sorted((model.get("api") or {}).items())
            if keep_endpoint(provider_id, key, endpoint)
        }
        if not api:
            continue
        entry: dict = {
            "id": model_id,
            "name": model.get("name") or model_id,
            "type": kind,
            "api": api,
        }
        if model.get("status"):
            entry["status"] = model["status"]
        if model.get("release_date"):
            entry["release_date"] = model["release_date"]
        if model.get("recommended_api"):
            entry["recommended_api"] = model["recommended_api"]
        tools = (model.get("capabilities") or {}).get("tools")
        if isinstance(tools, dict) and tools.get("supported") is not None:
            entry["capabilities"] = {"tools": {"supported": bool(tools["supported"])}}
        modalities = model.get("modalities") or {}
        if modalities.get("input"):
            entry["modalities"] = {"input": list(modalities["input"])}
        limit = {}
        for field in ("context", "output"):
            if (model.get("limit") or {}).get(field) is not None:
                limit[field] = model["limit"][field]
        if limit:
            entry["limit"] = limit
        models[model_id] = entry
    if not models:
        return None
    return {
        "id": provider_id,
        "name": provider.get("name") or provider_id,
        "doc": provider.get("doc"),
        "env": env,
        "models": models,
    }


def build_seed(api: dict, index: dict | None) -> tuple[bytes, int, int]:
    if index is not None:
        raw_provider_ids = set((index.get("providers") or {}).keys())
        api = {key: value for key, value in api.items() if key in raw_provider_ids}
    providers: dict[str, dict] = {}
    for provider_id, provider in sorted(api.items()):
        trimmed = trim_provider(provider_id, provider)
        if trimmed:
            providers[provider_id] = trimmed
    summaries: dict[str, dict] = {}
    for provider_id, provider in providers.items():
        types = []
        if any(model["type"] == "chat" for model in provider["models"].values()):
            types.append("chat")
        if any(model["type"] == "embedding" for model in provider["models"].values()):
            types.append("embedding")
        summaries[provider_id] = {
            "id": provider_id,
            "name": provider["name"],
            "doc": provider.get("doc"),
            "env": provider["env"],
            "model_count": len(provider["models"]),
            "types": types,
        }
    lines = [
        json.dumps(
            {"version": 1, "providers": summaries},
            sort_keys=True,
            separators=(",", ":"),
        )
    ]
    for provider in providers.values():
        lines.append(json.dumps(provider, sort_keys=True, separators=(",", ":")))
    raw = ("\n".join(lines) + "\n").encode()
    return (
        raw,
        len(providers),
        sum(len(provider["models"]) for provider in providers.values()),
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--api-json", help="read the v2 api.json snapshot from this file"
    )
    parser.add_argument(
        "--index-json", help="read the v2 index.json snapshot from this file"
    )
    parser.add_argument("--output", type=Path, default=OUTPUT)
    args = parser.parse_args()

    index = load_json(INDEX_URL, args.index_json)
    api = load_json(API_URL, args.api_json)
    raw, provider_count, model_count = build_seed(api, index)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_bytes(gzip.compress(raw, compresslevel=9, mtime=0))
    print(
        f"wrote {args.output} ({args.output.stat().st_size} bytes, "
        f"{provider_count} providers, {model_count} models)"
    )


if __name__ == "__main__":
    main()
