#!/usr/bin/env python3
"""Reset the testing VM's Pi model settings to the approved route.

Pi ships the approved model in its built-in catalog, so the route needs no custom
provider. Earlier provisioning wrote ``models.json`` entries that could send the
same model name to another endpoint; this drops the entry for the approved
provider and keeps the rest. It never reads or writes credentials. Run it inside
the disposable guest only.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from _model_profiles import resolve_model


def main() -> None:
    model = resolve_model("pi")
    provider, model_id = model.split("/", 1)
    agent = Path.home() / ".pi" / "agent"
    agent.mkdir(parents=True, exist_ok=True)

    models_path = agent / "models.json"
    if models_path.exists():
        models = _load(models_path)
        providers = models.get("providers")
        if isinstance(providers, dict):
            providers.pop(provider, None)
        _store(models_path, models)

    settings = _load(agent / "settings.json")
    settings["defaultProvider"] = provider
    settings["defaultModel"] = model_id
    settings["enabledModels"] = [model]
    _store(agent / "settings.json", settings)
    print(f"pi default model is {model}")


def _load(path: Path) -> dict[str, Any]:
    try:
        loaded = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return {}
    return loaded if isinstance(loaded, dict) else {}


def _store(path: Path, value: dict[str, Any]) -> None:
    path.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
