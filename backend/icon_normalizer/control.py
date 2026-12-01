"""Unified control entry: --json (one request on stdin) and --scheduled (worker).

Lock ordering rule: acquire sync.lock FIRST, then read config/rules, then build
the Engine. The whole initialization is covered by the error envelope.
"""
from __future__ import annotations

import argparse
import hashlib
import fcntl
import json
import os
import subprocess
import sys
import time
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, TYPE_CHECKING

from . import protocol as P
from . import service_control
from .config_store import (
    ConfigStore,
    atomic_write,
    load_overrides,
    read_json_file,
    write_json_file,
)
from .fingerprints import hash_icon_name, policy_fingerprint
from .dependencies import MODULES, missing_modules, require_image_runtime
from . import health
from . import renderer_owner
if TYPE_CHECKING:
    from .core.engine import Engine
from .errors import EXIT_BUSY, EXIT_OK, EXIT_OTHER, ProtocolError, reject
from .gsettings import load_interface_settings, read_icon_theme_cli
from .policy import Policy, PolicyDefaults
from .version import BACKEND_VERSION, CORE_VERSION
from .xdg import RuntimePaths, from_environment

LOCK_TIMEOUT_UI = 0.0        # UI writes do not wait
LOCK_TIMEOUT_READ = 0.1      # read operations wait up to 100ms per PROTOCOL.md §4
LOCK_TIMEOUT_WORKER = 0.75   # scheduled worker short-waits, then skips


@dataclass
class OperationContext:
    paths: RuntimePaths
    store: ConfigStore
    policy: Policy
    revision: str
    scheduled: bool
    lock: Any = None


# ---------------------------------------------------------------- locking
def _busy_probe(paths: RuntimePaths) -> bool:
    """Non-blocking lock probe; releases immediately."""
    try:
        paths.lock_path.parent.mkdir(parents=True, exist_ok=True)
        with open(paths.lock_path, "a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(lock, fcntl.LOCK_UN)
        return False
    except (BlockingIOError, OSError):
        return True


def _acquire(paths: RuntimePaths, timeout: float) -> Any | None:
    inherited = os.environ.get("ICON_NORMALIZER_LOCK_FD")
    if inherited is not None:
        # Private installer hand-off. Validate the descriptor against this
        # exact lock inode; inherited open-file descriptions keep the parent
        # lock held through revert and subsequent code removal.
        fd = int(inherited)
        actual, expected = os.fstat(fd), paths.lock_path.stat()
        if (actual.st_dev, actual.st_ino) != (expected.st_dev, expected.st_ino):
            raise RuntimeError("Inherited lock does not match sync.lock")
        lock = os.fdopen(os.dup(fd), "a")
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return lock
    paths.lock_path.parent.mkdir(parents=True, exist_ok=True)
    lock = open(paths.lock_path, "a")
    deadline = time.monotonic() + max(0.0, timeout)
    while True:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return lock
        except BlockingIOError:
            if time.monotonic() >= deadline:
                lock.close()
                return None
            time.sleep(0.05)


# ---------------------------------------------------------------- engine
def _defaults() -> PolicyDefaults:
    from .gsettings import default_base_theme

    return PolicyDefaults(base_theme=default_base_theme(None))


def _env_path_list(name: str) -> list[str] | None:
    """Colon-separated environment override; a test/deployment seam for sandboxes."""
    value = os.environ.get(name)
    if not value:
        return None
    return [p for p in value.split(":") if p]


def _build_engine(store: ConfigStore, policy: Policy, paths: RuntimePaths,
                  previous_source_theme: str | None = None,
                  scheduled: bool = False) -> Engine:
    """Caller holds the lock; assemble the engine with every dependency."""
    require_image_runtime()
    from .core.engine import Engine, EngineConfig, default_max_workers

    application_dirs = _env_path_list("ICON_NORMALIZER_APPLICATION_DIRS")
    icon_search_path = _env_path_list("ICON_NORMALIZER_ICON_SEARCH_PATH")
    config = EngineConfig(
        home=paths.home,
        theme_dir=paths.theme_dir,
        theme_name=paths.theme_name,
        state_dir=paths.state_dir,
        user_applications=paths.user_applications,
        desktop=os.environ.get("XDG_CURRENT_DESKTOP", "GNOME"),
        policy=policy,
        overrides=load_overrides(paths.libexec, paths.state_dir),
        user_rules=dict(store.load_rules().get("icons", {})),
        application_dirs=tuple(application_dirs) if application_dirs is not None else None,
        icon_search_path=tuple(icon_search_path) if icon_search_path is not None else None,
        settings=load_interface_settings(),
        max_workers=default_max_workers(scheduled=scheduled),
        previous_source_theme=previous_source_theme,
    )
    return Engine(config)


# ---------------------------------------------------------------- helpers
def _iso(payload: Any, unix_key: str) -> str | None:
    if not payload or not payload.get(unix_key):
        return None
    return datetime.fromtimestamp(payload[unix_key], tz=timezone.utc).isoformat()


def _now_iso() -> str:
    return datetime.now(tz=timezone.utc).isoformat()


def _store_for(paths: RuntimePaths, defaults: PolicyDefaults | None = None) -> ConfigStore:
    return ConfigStore(paths.state_dir, defaults or _defaults())


def _last_update(last_run: Any) -> str | None:
    if not isinstance(last_run, dict):
        return None
    if "last_updated_at_unix" in last_run:
        return _iso(last_run, "last_updated_at_unix")
    # Legacy counts include metadata writes; they cannot establish when output
    # artwork last changed. Keep unknown history explicit, even after upgrade.
    return None


# ---------------------------------------------------------------- operations
def op_status(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    paths = from_environment()
    units = service_control.units_status()
    config_exists = paths.config_path.exists()
    manifest = read_json_file(paths.manifest_path)
    baseline = read_json_file(paths.baseline_path)
    last_run = read_json_file(paths.last_run_path)
    last_scan = read_json_file(paths.last_scan_path)
    recovery_pending = any(p.exists() for p in (
        paths.pending_path, paths.settings_pending_path, paths.revert_pending_path))
    installed = bool(manifest or baseline)
    active_theme = read_icon_theme_cli()
    source_theme = (manifest or {}).get("base_theme") or (baseline or {}).get("icon_theme")

    policy = None
    revision = None
    rules: dict[str, Any] = {}
    if config_exists:
        try:
            store = _store_for(paths)
            try:
                policy = store.load_policy()
                rules = store.load_rules()
                revision = store.revision(policy, rules)
            except ValueError as exc:
                reject("INVALID_CONFIG", str(exc))
        except Exception as exc:
            return {
                "installed": installed, "backend_version": BACKEND_VERSION, "revision": None,
                "automatic": units["automatic"],
                "units": {k: dict(v) for k, v in units.items() if k in ("timer", "path")},
                "busy": _busy_probe(paths), "recovery_pending": recovery_pending,
                "active_theme": active_theme, "source_theme": source_theme,
                "overlay_in_use": (active_theme == paths.theme_name) if active_theme else None,
                "last_apply_at": _last_update(last_run),
                "last_check_at": _iso(last_run, "checked_at_unix"),
                "last_scan_at": _iso(last_scan, "checked_at_unix"),
                "summary": None, "stale": True,
                "last_error": {"code": "INVALID_CONFIG", "message": str(exc)[:200]},
                "diagnostics": ["config.json unreadable: " + str(exc)[:160]],
            }
    if not config_exists:
        revision = _store_for(paths).revision()
    busy = _busy_probe(paths)
    follow_error: dict[str, Any] | None = None
    try:
        from . import theme_follow

        follows_theme: bool | None = theme_follow.enabled(paths.state_dir)
    except ProtocolError as exc:
        follows_theme = None
        follow_error = {"code": exc.code, "message": exc.message, "details": exc.details,
                        "operation": "theme.sync"}
    rule_warnings: list[dict[str, Any]] = []
    if isinstance(last_run, dict):
        rule_warnings = last_run.get("rule_warnings") or []
    rules_health = None
    apps_rows = read_json_file(paths.last_run_apps_path)
    if isinstance(apps_rows, list):
        states = {key: 0 for key in ("active", "stale_source", "unbound", "invalid", "none")}
        for row in apps_rows:
            state = row.get("rule_state") if isinstance(row, dict) else None
            if state in states:
                states[state] += 1
        rules_health = {
            "states": states,
            "warnings": len(last_run.get("rule_warnings") or [])
            if isinstance(last_run, dict) else 0,
        }
    summary = None
    stale = True
    if last_run and last_run.get("summary") and manifest:
        summary = last_run["summary"]
        summary_policy = last_run.get("policy_sha256") or manifest.get("policy_sha256")
        stale = summary_policy is None or (
            policy is not None and summary_policy != policy_fingerprint(policy)
        )
        applied_revision = last_run.get("revision")
        if applied_revision is not None:
            stale = stale or applied_revision != revision
        elif rules.get("icons"):
            # Legacy records cannot prove that current rules were applied.
            # One successful apply writes the full policy+rules revision.
            stale = True
    if (manifest or {}).get("restored"):
        summary = None
    error = health.status_error(paths.state_dir)
    if follow_error is not None and not (error and all(
            error.get(key) == follow_error[key] for key in ("code", "message", "details"))):
        # Read-only detection works even before the next worker run. Retain a
        # matching persisted receipt's first/last occurrence and count.
        error = follow_error
    missing = missing_modules()
    if missing:
        recorded_module = (error or {}).get("details", {}).get("module", "")
        same_dependency = isinstance(recorded_module, str) and any(
            recorded_module == MODULES[label] or recorded_module.startswith(MODULES[label] + ".")
            for label in missing)
        if error and error.get("code") == "DEPENDENCY_MISSING" and same_dependency:
            error = {**error, "details": {**error.get("details", {}), "missing": missing}}
        else:
            error = {"code": "DEPENDENCY_MISSING", "message": "Missing dependencies: " + ", ".join(missing),
                     "details": {"missing": missing}, "operation": "dependencies"}
    heartbeat = read_json_file(paths.state_dir / "maintenance-heartbeat.json")
    last_check_unix: Any = last_run.get("checked_at_unix") if isinstance(last_run, dict) else None
    if isinstance(heartbeat, dict):
        hb_unix = heartbeat.get("checked_at_unix") or heartbeat.get("at_unix")
        if isinstance(hb_unix, (int, float)) and (
            not isinstance(last_check_unix, (int, float)) or hb_unix > last_check_unix
        ):
            last_check_unix = hb_unix
    return {
        "installed": installed,
        "backend_version": BACKEND_VERSION,
        "revision": revision,
        "automatic": units["automatic"],
        "units": {k: dict(v) for k, v in units.items() if k in ("timer", "path")},
        "busy": busy,
        "recovery_pending": recovery_pending,
        "active_theme": active_theme,
        "source_theme": source_theme,
        "overlay_in_use": (active_theme == paths.theme_name) if active_theme else None,
        "last_apply_at": _last_update(last_run),
        "last_check_at": (
            datetime.fromtimestamp(last_check_unix, tz=timezone.utc).isoformat()
            if isinstance(last_check_unix, (int, float))
            else None
        ),
        "last_scan_at": _iso(last_scan, "checked_at_unix"),
        "summary": summary,
        "rules_health": rules_health,
        "rule_warnings": rule_warnings,
        "stale": stale,
        "last_error": error,
        "theme_follow": follows_theme,
        "restored": (manifest or {}).get("restored") is True,
        "guarded_theme_sync": True,
    }


def op_doctor(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    paths = from_environment()
    checks: dict[str, dict[str, Any]] = {}
    try:
        from PIL import Image  # noqa: F401

        checks["pillow"] = {"ok": True}
    except Exception as exc:
        checks["pillow"] = {"ok": False, "detail": str(exc)[:120]}
    try:
        import numpy  # noqa: F401

        checks["numpy"] = {"ok": True}
    except Exception as exc:
        checks["numpy"] = {"ok": False, "detail": str(exc)[:120]}
    try:
        import gi

        gi.require_version("Gtk", "3.0")
        from gi.repository import Gtk  # noqa: F401

        checks["gtk3"] = {"ok": True}
    except Exception as exc:
        checks["gtk3"] = {"ok": False, "detail": str(exc)[:120]}
    from .theme import _cache_binary

    checks["gtk_update_icon_cache"] = {"ok": _cache_binary() is not None}
    units = service_control.units_status()
    checks["systemd_user"] = {"ok": units["available"], "automatic": units["automatic"]}
    checks["gnome_shell_extension_dir"] = {
        "ok": (paths.home / ".local/share/gnome-shell/extensions").is_dir()
    }
    # Rules audit: informational, so a stale rule never makes doctor fail.
    try:
        user_rules = _store_for(paths).load_rules().get("icons", {})
    except Exception:
        user_rules = {}
    try:
        reviewed = load_overrides(paths.libexec, paths.state_dir).get("icons", {})
    except Exception:
        reviewed = {}
    last_run = read_json_file(paths.last_run_path)
    warnings = last_run.get("rule_warnings") if isinstance(last_run, dict) else None
    checks["rules"] = {
        "ok": True,
        "user_rules": len(user_rules),
        "reviewed_overrides": len(reviewed),
        "warnings": len(warnings or []),
        "errors": [w.get("error") for w in (warnings or [])][:10],
    }
    missing = [k for k, v in checks.items() if not v["ok"]]
    return {
        "ok_all": not missing,
        "checks": checks,
        "missing": missing,
        "install_hint": (
            "sudo apt install gir1.2-gtk-3.0 python3-gi python3-pil python3-numpy "
            "gtk-update-icon-cache"
            if missing
            else None
        ),
    }


def _rows_to_groups(rows: list[dict[str, Any]], rules: dict[str, Any]) -> list[dict[str, Any]]:
    """Map engine rows to the wire 'groups' shape (icon_id keyed, UI-consumable)."""
    if not rows:
        return []
    # Defer importing core.classification until image runtime is already loaded.
    from .core.classification import lookup_rule
    groups: list[dict[str, Any]] = []
    for row in rows:
        icon_name = str(row.get("icon_name"))
        icon_id = hash_icon_name(icon_name)
        # Match engine lookup_rule_ex (sha256 id -> raw icon_name -> unique basename)
        # so legacy raw-path entries in user-rules.json stay visible in scan.
        rule = lookup_rule(rules, icon_name)
        skipped = bool(rule and rule.get("skip"))
        cls = row.get("class")
        auto_class = row.get("auto_class") or cls
        stale = False
        if rule and not rule.get("skip") and rule.get("classification") not in (None, "auto"):
            expected_sha = rule.get("source_sha256")
            if expected_sha and expected_sha != row.get("source_sha256"):
                stale = True
                cls = auto_class
        action, reason = row.get("action"), row.get("reason")
        if skipped:
            action, reason = "skipped", "user_skip"
        if not row.get("source_path"):
            if action != "excluded":
                action, reason = "unresolved", row.get("reason") or "source_unavailable"
        manual_user = bool(
            rule and not stale and rule.get("classification") not in (None, "auto")
        )
        origin = (
            "user"
            if manual_user or row.get("classification_confidence") == "user"
            else "reviewed" if row.get("classification_confidence") == "reviewed" else "automatic"
        )
        groups.append({
            "icon_id": icon_id,
            "icon_name": icon_name,
            "names": row.get("names", []),
            "desktop_ids": row.get("desktop_ids", []),
            "source_path": row.get("source_path"),
            "source_sha256": row.get("source_sha256"),
            "source_ratio": row.get("source_ratio"),
            "classification": cls,
            "classification_origin": origin,
            "classification_stale": stale,
            "suggested_class": row.get("suggested_class"),
            "action": action,
            "reason": reason,
            "skipped": skipped,
        })
    return groups


def op_scan(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    assert ctx is not None  # write/read ops always run under the lock
    engine = _build_engine(ctx.store, ctx.policy, ctx.paths)
    result = engine.sync(apply=False)
    rules = ctx.store.load_rules().get("icons", {})
    groups = _rows_to_groups(result.get("apps", []), rules)
    payload = {
        "revision": ctx.revision,
        "checked_at_unix": time.time(),
        "checked_at": _now_iso(),
        "summary": result.get("summary"),
        "groups": groups,
    }
    write_json_file(ctx.paths.last_scan_path, payload)
    warnings = result.get("warnings") or []
    return {
        "revision": ctx.revision,
        "effective_policy": {
            "target": ctx.policy.target,
            "deadband": ctx.policy.deadband,
            "inner": ctx.policy.inner,
        },
        "summary": result.get("summary"),
        "groups": groups,
        "checked_at": payload["checked_at"],
        "warnings": (
            [{"code": "UNRESOLVED", "message": "存在未解析图标",
              "details": {"count": len(warnings)}}]
            if warnings
            else []
        ),
    }


def op_preview(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    assert ctx is not None  # write/read ops always run under the lock
    require_image_runtime()
    from .preview import preview as run_preview

    return run_preview(
        args,
        paths=ctx.paths,
        store=ctx.store,
        policy=ctx.policy,
        revision=ctx.revision,
        search_path=_env_path_list("ICON_NORMALIZER_ICON_SEARCH_PATH"),
    )


def op_configure(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    assert ctx is not None  # write/read ops always run under the lock
    if args["expected_revision"] != ctx.revision:
        reject("REVISION_CONFLICT", "策略已被其他上下文修改；请刷新后重试",
               details={"current_revision": ctx.revision})
    try:
        updated = ctx.store.apply_patch(ctx.policy, args["patch"])
    except ValueError as exc:
        reject("INVALID_CONFIG", str(exc))
    changed = ctx.store.write_policy_if_changed(updated)
    return {
        "revision": ctx.store.revision(updated),
        "effective_policy": updated.to_dict(),
        "changed": changed,
    }


def _prune_local_override(store: Any, icon_id: str) -> None:
    """Reset-to-automatic must also release a machine-local reviewed override."""
    path = Path(store.state_dir) / "overrides.json"
    if not path.exists():
        return
    data = read_json_file(path) or {}
    icons = data.get("icons")
    if not isinstance(icons, dict) or not icons:
        return
    removed = [key for key in list(icons)
               if key == icon_id
               or hashlib.sha256(key.encode("utf-8")).hexdigest() == icon_id]
    if not removed:
        return
    for key in removed:
        icons.pop(key, None)
    atomic_write(path, json.dumps(data, ensure_ascii=False).encode("utf-8"), 0o600)


def op_rules_set(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    assert ctx is not None  # write/read ops always run under the lock
    if args["expected_revision"] != ctx.revision:
        reject("REVISION_CONFLICT", "策略已被其他上下文修改；请刷新后重试",
               details={"current_revision": ctx.revision})
    store = ctx.store
    rules = store.load_rules()
    icons = rules["icons"]
    icon_id = args["icon_id"]
    rule = args["rule"]
    # Legacy user-rules.json may store raw icon paths; find them by sha256(key).
    legacy_keys = [k for k in icons if k != icon_id and hash_icon_name(k) == icon_id]
    if "skip" in rule and set(rule) <= {"skip", "keep_desktop_override"}:
        previous = icons.get(icon_id) or (icons.get(legacy_keys[0]) if legacy_keys else None)
        for k in legacy_keys:
            icons.pop(k, None)
        if previous is not None and not isinstance(previous, dict):
            reject("INVALID_CONFIG", "现有图标规则损坏；请先检查配置")
        enabled = rule["skip"]
        if previous is None:
            if not enabled:
                return {"revision": ctx.revision, "rule": {"reset": True}}
            # The absence of a classification records that this rule exists
            # only to skip the icon; unskipping restores reviewed overrides.
            skip_entry: dict[str, Any] = {"skip": True}
            if rule.get("keep_desktop_override"):
                skip_entry["keep_desktop_override"] = True
            icons[icon_id] = skip_entry
        elif not enabled and (previous == {"skip": True} or
                              previous == {"skip": True, "classification": "auto"}):
            # The second shape was created by the pre-3.1.6 frontend.
            icons.pop(icon_id)
        else:
            updated = dict(previous)
            if enabled and not updated.get("skip") and updated.get("classification") == "auto":
                # Distinguish an explicitly selected auto rule from the old
                # frontend's indistinguishable skip-only auto rule.
                updated["_skip_preserve_auto"] = True
            if not enabled:
                updated.pop("_skip_preserve_auto", None)
            if "keep_desktop_override" in rule:
                if rule["keep_desktop_override"]:
                    updated["keep_desktop_override"] = True
                else:
                    updated.pop("keep_desktop_override", None)
            updated["skip"] = enabled
            icons[icon_id] = updated
    elif rule.get("reset"):
        icons.pop(icon_id, None)
        for k in legacy_keys:
            icons.pop(k, None)
        # A reviewed override for the same icon lives in the machine-local file;
        # clearing the user rule alone would leave its warning behind forever.
        _prune_local_override(ctx.store, icon_id)
    else:
        entry: dict[str, Any] = {"skip": rule["skip"], "classification": rule["classification"]}
        if rule.get("source_sha256"):
            entry["source_sha256"] = rule["source_sha256"]
        if rule.get("keep_desktop_override"):
            entry["keep_desktop_override"] = True
        for k in legacy_keys:
            icons.pop(k, None)
        icons[icon_id] = entry
    store.write_rules_if_changed(rules)
    return {"revision": store.revision(), "rule": icons.get(icon_id, {"reset": True})}


def op_apply(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    assert ctx is not None  # write/read ops always run under the lock
    # Never let two renderers alternate on the same theme (ADR-0008).
    renderer_owner.guard(ctx.paths.state_dir)
    if args["expected_revision"] != ctx.revision:
        reject("REVISION_CONFLICT", "策略已被其他上下文修改；请刷新后重试",
               details={"current_revision": ctx.revision})
    result = _apply_current(ctx, activate=args["activate"])
    health.resolve(ctx.paths.state_dir)
    return {
        "revision": ctx.revision,
        "summary": result.get("summary"),
        "file_operations": result.get("file_operations"),
        "recovered_transaction": result.get("recovered_transaction", False),
        # The file transaction and the theme switch commit separately; keep the
        # activation outcome visible through the CLI/protocol boundary.
        "theme_activation": result.get("theme_activation"),
        "applied": result.get("applied", True),
    }


def _apply_current(ctx: OperationContext, *, activate: bool,
                   automatic_follow: bool = False, sync_only: bool = False,
                   expected_theme: str | None = None, follow_variant: bool = False) -> dict[str, Any]:
    from . import theme_follow
    from .gsettings import current_accent_color, current_color_scheme, current_icon_theme
    paths = ctx.paths
    settings = load_interface_settings()
    selected = current_icon_theme(settings)
    unchanged = {"changed": False, "revision": ctx.revision, "source_theme": ctx.policy.base_theme}
    if expected_theme is not None and selected != expected_theme:
        return {**unchanged, "theme_activation": "superseded"}

    manifest = read_json_file(paths.manifest_path) or {}
    initialized = bool(manifest.get("policy_sha256"))
    if automatic_follow and (manifest.get("restored") or not initialized):
        return unchanged
    following = theme_follow.enabled(paths.state_dir)
    source = ctx.policy.base_theme
    target = source
    raw_selection = bool(selected and selected != paths.theme_name)
    search_paths = theme_follow.default_icon_search_paths(paths.home)
    if following and (initialized or activate):
        if raw_selection and selected is not None:
            if automatic_follow:
                target = selected
            elif activate:
                try:
                    theme_follow.transition_policy(ctx.policy, selected, search_paths)
                except ProtocolError as exc:
                    if exc.code != "SOURCE_UNAVAILABLE":
                        raise
                else:
                    target = selected
        elif follow_variant and selected == paths.theme_name:
            target = theme_follow.resolve_system_variant(
                source, current_color_scheme(settings) == "prefer-dark",
                current_accent_color(settings), search_paths)
    reactivate = automatic_follow and following and initialized and raw_selection
    if sync_only and target == source and not reactivate:
        return unchanged
    baseline = read_json_file(paths.baseline_path) or {}
    update_restore = (automatic_follow and following and raw_selection
                      and baseline.get("icon_theme") != target)
    if target == source and not update_restore:
        engine = _build_engine(ctx.store, ctx.policy, paths)
        result = engine.sync(apply=True, activate=activate or reactivate, activate_if_theme=selected)
        return {**result, **unchanged}

    updated = theme_follow.transition_policy(ctx.policy, target, search_paths)
    baseline_doc = theme_follow.baseline_document(paths.baseline_path, updated, target)
    engine = _build_engine(ctx.store, updated, paths, previous_source_theme=ctx.policy.base_theme)
    changes = {
        paths.config_path: json.dumps(ctx.store.policy_document(updated), ensure_ascii=False, indent=2).encode(),
        paths.baseline_path: json.dumps(baseline_doc, ensure_ascii=False, indent=2).encode(),
    }
    result = engine.sync(apply=True, activate=activate or reactivate,
                         state_changes=changes, activate_if_theme=selected)
    ctx.policy = updated
    ctx.revision = ctx.store.revision(updated)
    return {**result, "changed": True, "revision": ctx.revision, "source_theme": target}


def op_profiles_list(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    assert ctx is not None
    from .profiles import ProfilesStore

    return ProfilesStore(ctx.paths.state_dir).catalog()


def op_profiles_save(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    assert ctx is not None
    from .profiles import ProfilesStore

    return ProfilesStore(ctx.paths.state_dir).save(args)


def op_profiles_delete(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    assert ctx is not None
    from .profiles import ProfilesStore

    return ProfilesStore(ctx.paths.state_dir).delete(args)


def op_theme_follow(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    assert ctx is not None
    from . import theme_follow

    theme_follow.set_enabled(ctx.paths.state_dir, args["enabled"])
    return {"enabled": args["enabled"]}


def op_theme_sync(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    assert ctx is not None
    from . import theme_follow

    if not theme_follow.enabled(ctx.paths.state_dir) or service_control.units_status()["automatic"] not in ("on", "partial"):
        return {"changed": False, "revision": ctx.revision, "source_theme": ctx.policy.base_theme}
    result = _apply_current(ctx, activate=False, automatic_follow=True, sync_only=True,
                            expected_theme=args.get("expected_icon_theme"),
                            follow_variant=args.get("follow_system_variant", True))
    if result.get("applied"):
        health.resolve(ctx.paths.state_dir)
    return result


def op_automation(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    result = service_control.set_enabled(args["enabled"])
    if not result["ok"]:
        reject("AUTOMATION_FAILED", "systemd 触发器操作失败，已尝试恢复操作前状态",
               details={"units": result["units"]})
    assert ctx is not None
    health.resolve(ctx.paths.state_dir, "automation")
    return {"enabled": args["enabled"], "units": result["units"]}


def op_revert(args: dict[str, Any], ctx: OperationContext | None) -> dict[str, Any]:
    assert ctx is not None  # write/read ops always run under the lock
    from .core.transaction import atomic_write, durable_unlink

    renderer_owner.guard(ctx.paths.state_dir)
    engine = _build_engine(ctx.store, ctx.policy, ctx.paths)
    before = service_control.units_status()
    if any(not isinstance(before[name].get(key), bool)
           for name in ("timer", "path") for key in ("enabled", "active")):
        reject("AUTOMATION_FAILED", "无法确认自动维护状态；还原尚未开始")
    paths = ctx.paths
    journal = {
        "stage": "revert_prepared", "units_before": before,
        "manifest_before_sha": _file_sha(paths.manifest_path),
        "manifest_after_sha": hashlib.sha256(engine.revert_manifest_bytes()).hexdigest(),
    }
    atomic_write(paths.revert_pending_path, json.dumps(journal).encode(), 0o600)
    automation = service_control.set_enabled(False)
    if not automation["ok"]:
        restored = service_control.restore_units(before)
        if restored["ok"]:
            durable_unlink(paths.revert_pending_path)
        reject("AUTOMATION_FAILED", "停止自动维护失败；未执行文件还原",
               details={"units": restored["units"], "restored": restored["ok"]})
    try:
        result = engine.revert()
    except Exception:
        if not paths.pending_path.exists() and not paths.settings_pending_path.exists():
            restored = service_control.restore_units(before)
            if restored["ok"]:
                durable_unlink(paths.revert_pending_path)
        raise
    durable_unlink(paths.revert_pending_path)
    durable_unlink(paths.state_dir / "fast-stamp.json")
    health.resolve(paths.state_dir)
    return {
        "restored_theme": result.get("restored_theme"),
        "removed_managed_files": result.get("removed_managed_files", 0),
        "automation": automation["units"],
        "ok": result.get("ok", True),
        "reverted": result.get("reverted", True),
    }


OPERATIONS = {
    "status": op_status,
    "doctor": op_doctor,
    "scan": op_scan,
    "preview": op_preview,
    "configure": op_configure,
    "rules.set": op_rules_set,
    "apply": op_apply,
    "automation.set": op_automation,
    "revert": op_revert,
    "profiles.list": op_profiles_list,
    "profiles.save": op_profiles_save,
    "profiles.delete": op_profiles_delete,
    "theme.follow": op_theme_follow,
    "theme.sync": op_theme_sync,
}

WRITE_OPS = {"configure", "rules.set", "apply", "automation.set", "revert", "theme.sync"}


# ---------------------------------------------------------------- recovery
def _finish_settings_commit(paths: RuntimePaths, data: dict[str, Any]) -> None:
    from .gsettings import finish_pending_theme

    finish_pending_theme(load_interface_settings(), paths.settings_pending_path, paths.manifest_path)


def _file_sha(path: Path) -> str | None:
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.exists() else None


def _finish_revert_commit(paths: RuntimePaths) -> None:
    from .core.transaction import durable_unlink

    data = read_json_file(paths.revert_pending_path) or {}
    if data.get("stage") != "revert_prepared":
        raise RuntimeError("Unknown revert recovery journal stage")
    digest = _file_sha(paths.manifest_path)
    if digest == data.get("manifest_after_sha"):
        result = service_control.set_enabled(False)
    elif digest == data.get("manifest_before_sha"):
        result = service_control.restore_units(data["units_before"])
    else:
        raise RuntimeError("Manifest changed externally during revert recovery")
    if not result["ok"]:
        reject("AUTOMATION_FAILED", "还原恢复尚未完成；自动维护状态恢复失败",
               details={"units": result["units"]})
    durable_unlink(paths.revert_pending_path)


def _recover_transactions(ctx: OperationContext) -> None:
    paths = ctx.paths
    if paths.pending_path.exists():
        engine = _build_engine(ctx.store, ctx.policy, paths)
        engine.recover()
    settings_pending = paths.settings_pending_path
    if settings_pending.exists():
        data = read_json_file(settings_pending) or {}
        _finish_settings_commit(paths, data)
    if paths.revert_pending_path.exists():
        _finish_revert_commit(paths)


def _record_error(paths: RuntimePaths, exc: ProtocolError) -> None:
    health.record_error(paths.state_dir, exc)


# ---------------------------------------------------------------- dispatch
def _launcher_stamp(paths: RuntimePaths) -> tuple[tuple[str, int, int], ...]:
    from .desktop import application_roots

    roots = _env_path_list("ICON_NORMALIZER_APPLICATION_DIRS")
    directories = [Path(p) for p in roots] if roots is not None else application_roots(paths.home)
    entries: list[tuple[str, int, int]] = []
    for directory in directories:
        for path in directory.rglob("*.desktop"):
            try:
                info = path.stat()
                entries.append((str(path), info.st_mtime_ns, info.st_size))
            except FileNotFoundError:
                continue
    return tuple(sorted(entries))


_FAST_STAMP_NAME = "fast-stamp.json"
_HEARTBEAT_NAME = "maintenance-heartbeat.json"
_FAST_FULL_VERIFY_INTERVAL_S = 86400.0


def _stat_pair(path: Path) -> list[int] | None:
    try:
        st = path.stat()
    except OSError:
        return None
    return [int(st.st_mtime_ns), int(st.st_size)]


def _launcher_stamp_digest(stamp: tuple[tuple[str, int, int], ...]) -> str:
    h = hashlib.sha256()
    for p, mtime_ns, size in stamp:
        h.update(f"{p}\0{mtime_ns}\0{size}\n".encode())
    return h.hexdigest()


def _icon_search_watch_paths(paths: RuntimePaths, base_theme: str) -> list[Path]:
    from . import theme_follow

    roots = [Path(p) for p in theme_follow.default_icon_search_paths(paths.home)]
    watched: list[Path] = []
    for root in roots:
        if root.resolve() == paths.theme_dir.resolve() if root.exists() and paths.theme_dir.exists() else False:
            continue
        watched.append(root)
        for name in (base_theme, "hicolor"):
            theme_root = root / name
            if theme_root.exists():
                watched.append(theme_root)
                watched.append(theme_root / "icon-theme.cache")
    return watched


def _write_heartbeat(paths: RuntimePaths, now: float) -> None:
    from .core.transaction import atomic_write

    payload = {
        "schema_version": 1,
        "ok": True,
        "code": None,
        "at_unix": now,
        "checked_at_unix": now,
    }
    atomic_write(
        paths.state_dir / _HEARTBEAT_NAME,
        json.dumps(payload, separators=(",", ":")).encode(),
        0o600,
    )


def _write_fast_stamp(paths: RuntimePaths, ctx: OperationContext, result: dict[str, Any]) -> None:
    from . import theme_follow
    from .core.transaction import atomic_write
    from .theme import MARKER_FILE

    manifest = read_json_file(paths.manifest_path)
    if not isinstance(manifest, dict) or manifest.get("restored"):
        return
    base_theme = str(manifest.get("base_theme") or ctx.policy.base_theme)
    items = manifest.get("items") or {}
    sources: dict[str, list[int] | None] = {}
    targets: dict[str, list[int] | None] = {}
    for item in items.values():
        if not isinstance(item, dict):
            continue
        src = item.get("source_path")
        if isinstance(src, str) and src not in sources:
            sources[src] = _stat_pair(Path(src))
        for tpath in (item.get("files") or {}):
            targets[str(tpath)] = _stat_pair(Path(tpath))
    for dpath in (manifest.get("desktop_overrides") or {}):
        targets[str(dpath)] = _stat_pair(Path(dpath))
    for extra in (paths.theme_dir / "index.theme", paths.theme_dir / MARKER_FILE):
        targets[str(extra)] = _stat_pair(extra)
    theme_dirs: dict[str, list[int] | None] = {str(paths.theme_dir): _stat_pair(paths.theme_dir)}
    for n in ctx.policy.sizes:
        d = paths.theme_dir / f"{n}x{n}" / "apps"
        theme_dirs[str(d)] = _stat_pair(d)
    search_stats = {
        str(p): _stat_pair(p) for p in _icon_search_watch_paths(paths, base_theme)
    }
    now = time.time()
    stamp = {
        "version": 1,
        "backend_version": BACKEND_VERSION,
        "core_version": CORE_VERSION,
        "revision": ctx.revision,
        "desktop": os.environ.get("XDG_CURRENT_DESKTOP", "GNOME"),
        "base_theme": base_theme,
        "theme_follow": theme_follow.enabled(paths.state_dir),
        "owner": renderer_owner.owner(paths.state_dir),
        "selected_theme": read_icon_theme_cli(),
        "env_overrides": [
            os.environ.get("ICON_NORMALIZER_APPLICATION_DIRS"),
            os.environ.get("ICON_NORMALIZER_ICON_SEARCH_PATH"),
        ],
        "manifest_stat": _stat_pair(paths.manifest_path),
        "overrides_stat": {
            str(paths.libexec / "overrides.json"): _stat_pair(paths.libexec / "overrides.json"),
            str(paths.user_overrides_path): _stat_pair(paths.user_overrides_path),
        },
        "launcher_sha": _launcher_stamp_digest(_launcher_stamp(paths)),
        "sources": sources,
        "targets": targets,
        "theme_dirs": theme_dirs,
        "search_stats": search_stats,
        "full_verify_at_unix": now,
    }
    atomic_write(
        paths.state_dir / _FAST_STAMP_NAME,
        json.dumps(stamp, ensure_ascii=False, separators=(",", ":")).encode(),
        0o600,
    )
    _write_heartbeat(paths, now)


def _fast_scheduled_ok(paths: RuntimePaths, ctx: OperationContext) -> bool:
    from . import theme_follow
    from .theme import ThemeDirectory

    following = theme_follow.enabled(paths.state_dir)
    stamp = read_json_file(paths.state_dir / _FAST_STAMP_NAME)
    if not isinstance(stamp, dict) or stamp.get("version") != 1:
        return False
    if stamp.get("backend_version") != BACKEND_VERSION or stamp.get("core_version") != CORE_VERSION:
        return False
    if stamp.get("revision") != ctx.revision:
        return False
    if stamp.get("desktop") != os.environ.get("XDG_CURRENT_DESKTOP", "GNOME"):
        return False
    if stamp.get("theme_follow") is not following:
        return False
    if stamp.get("owner") != "python" or renderer_owner.owner(paths.state_dir) != "python":
        return False
    if stamp.get("env_overrides") != [
        os.environ.get("ICON_NORMALIZER_APPLICATION_DIRS"),
        os.environ.get("ICON_NORMALIZER_ICON_SEARCH_PATH"),
    ]:
        return False
    full_at = stamp.get("full_verify_at_unix")
    now = time.time()
    if not isinstance(full_at, (int, float)) or now - full_at >= _FAST_FULL_VERIFY_INTERVAL_S:
        return False
    if _stat_pair(paths.manifest_path) != stamp.get("manifest_stat"):
        return False
    for path_str, expected_stat in (stamp.get("overrides_stat") or {}).items():
        if _stat_pair(Path(path_str)) != expected_stat:
            return False
    if stamp.get("launcher_sha") != _launcher_stamp_digest(_launcher_stamp(paths)):
        return False
    for path_str, expected_stat in (stamp.get("theme_dirs") or {}).items():
        if _stat_pair(Path(path_str)) != expected_stat:
            return False
    for path_str, expected_stat in (stamp.get("targets") or {}).items():
        if expected_stat is None or _stat_pair(Path(path_str)) != expected_stat:
            return False
    for path_str, expected_stat in (stamp.get("sources") or {}).items():
        if expected_stat is None or _stat_pair(Path(path_str)) != expected_stat:
            return False
    search_stats = stamp.get("search_stats") or {}
    base_theme = str(stamp.get("base_theme") or ctx.policy.base_theme)
    current_search = _icon_search_watch_paths(paths, base_theme)
    if len(current_search) != len(search_stats):
        return False
    for p in current_search:
        if str(p) not in search_stats or _stat_pair(p) != search_stats[str(p)]:
            return False
    if read_icon_theme_cli() != stamp.get("selected_theme"):
        return False
    if not ThemeDirectory(paths.theme_dir, paths.theme_name).cache_valid():
        return False
    _write_heartbeat(paths, now)
    return True


def handle(raw: bytes, scheduled: bool, paths: RuntimePaths | None = None) -> int:
    effective_paths = paths or from_environment()
    rid: str | None = None
    op: str | None = None
    try:
        _payload, rid, op, args = P.parse_request(raw)
        args = P.validate(op, args)
    except ProtocolError as exc:
        exc.request_id, exc.operation = rid, op
        P.emit(P.response_err(exc))
        return exc.exit_code
    recorded = False
    try:
        if op in ("status", "doctor"):
            try:
                result = OPERATIONS[op](args, None)
            except ProtocolError as exc:
                exc.request_id, exc.operation = rid, op
                P.emit(P.response_err(exc))
                _record_error(effective_paths, exc)
                return exc.exit_code
            P.emit(P.response_ok(rid, op, result))
            return EXIT_OK
        if scheduled:
            timeout = LOCK_TIMEOUT_WORKER
        elif op in ("scan", "preview", "profiles.list"):
            timeout = LOCK_TIMEOUT_READ
        else:
            timeout = LOCK_TIMEOUT_UI
        lock = _acquire(effective_paths, timeout)
        if lock is None:
            reject("BUSY", "后台正在处理图标，请稍后重试", retryable=True,
                   request_id=rid, operation=op)
        with lock:
            try:
                store = _store_for(effective_paths)
                try:
                    policy = store.load_policy()
                    revision = store.revision(policy)
                except ValueError as exc:
                    reject("INVALID_CONFIG", str(exc))
                ctx = OperationContext(
                    paths=effective_paths, store=store, policy=policy,
                    revision=revision, scheduled=scheduled, lock=lock,
                )
                if op in ("scan", "preview"):
                    # scan must never repair production files; only report.
                    if (
                        effective_paths.pending_path.exists()
                        or effective_paths.settings_pending_path.exists()
                        or effective_paths.revert_pending_path.exists()
                    ):
                        reject("RECOVERY_REQUIRED", "存在未完成正式事务；请执行 apply 恢复",
                               request_id=rid, operation=op)
                elif op in WRITE_OPS:
                    if op in ("apply", "revert", "theme.sync"):
                        renderer_owner.guard(effective_paths.state_dir)
                    _recover_transactions(ctx)
                    # Migration recovery can roll config.json back as well as icons.
                    ctx.policy = store.load_policy()
                    ctx.revision = store.revision(ctx.policy)
                result = OPERATIONS[op](args, ctx)
            except Exception as exc:
                fault = exc if isinstance(exc, ProtocolError) else ProtocolError(
                    "INTERNAL_ERROR", f"{type(exc).__name__}: {exc}")
                fault.request_id, fault.operation = rid, op
                _record_error(effective_paths, fault)
                recorded = True
                raise
        P.emit(P.response_ok(rid, op, result))
        return EXIT_OK
    except ProtocolError as exc:
        exc.request_id = exc.request_id or rid
        exc.operation = exc.operation or op
        P.emit(P.response_err(exc))
        if not recorded:
            _record_error(effective_paths, exc)
        return exc.exit_code
    except Exception as exc:  # envelope must survive any backend failure
        err = ProtocolError("INTERNAL_ERROR", f"{type(exc).__name__}: {exc}",
                            request_id=rid, operation=op)
        P.emit(P.response_err(err))
        if not recorded:
            _record_error(effective_paths, err)
        return EXIT_OTHER


def _run_scheduled(paths: RuntimePaths) -> int:
    lock = _acquire(paths, LOCK_TIMEOUT_WORKER)
    if lock is None:
        # EXIT_BUSY is a normal skip, not a failure; make the reason visible in
        # the journal instead of leaving a bare non-zero exit.
        print("icon-normalizer: skipped, another instance holds sync.lock",
              file=sys.stderr)
        return EXIT_BUSY
    with lock:
        try:
            renderer_owner.guard(paths.state_dir)
            store = _store_for(paths)
            policy = store.load_policy()
            ctx = OperationContext(
                paths=paths, store=store, policy=policy,
                revision=store.revision(policy), scheduled=True,
            )
            _recover_transactions(ctx)
            ctx.policy = store.load_policy()
            ctx.revision = store.revision(ctx.policy)
            # A queued worker must not recreate files after a completed revert.
            if service_control.units_status()["automatic"] == "off":
                return EXIT_OK
            if _fast_scheduled_ok(paths, ctx):
                health.resolve(paths.state_dir)
                return EXIT_OK
            # A path event arriving while its oneshot is active can otherwise
            # be consumed without a new run. Recheck launchers after commit;
            # our own Icon= rewrite causes at most one extra no-op pass.
            for _attempt in range(3):
                before = _launcher_stamp(paths)
                manifest = read_json_file(paths.manifest_path) or {}
                if manifest.get("restored"):
                    break
                # The Shell listener owns theme selection. Timer and path
                # maintenance refresh the saved source without changing it.
                if renderer_owner.owner(paths.state_dir) == "python" or not manifest:
                    result = _build_engine(ctx.store, ctx.policy, paths, scheduled=True).sync(apply=True)
                    if (
                        isinstance(result, dict)
                        and result.get("ok") is True
                        and not result.get("warnings")
                    ):
                        _write_fast_stamp(paths, ctx, result)
                else:
                    _apply_current(ctx, activate=False, automatic_follow=True)
                if _launcher_stamp(paths) == before:
                    break
            health.resolve(paths.state_dir)
            return EXIT_OK
        except ProtocolError as exc:
            _record_error(paths, exc)
            return exc.exit_code
        except Exception as exc:
            err = ProtocolError("INTERNAL_ERROR", f"{type(exc).__name__}: {exc}")
            _record_error(paths, err)
            return EXIT_OTHER


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="icon-normalizer",
                                 description="Icon Normalizer unified backend control")
    ap.add_argument("--json", action="store_true",
                    help="one JSON request on stdin, one JSON response on stdout")
    ap.add_argument("--scheduled", action="store_true",
                    help="systemd worker mode: apply with current policy, no stdin")
    args = ap.parse_args(argv)
    paths = from_environment()
    if args.scheduled:
        return _run_scheduled(paths)
    if not args.json:
        ap.error("use --json (stdin request) or --scheduled")
    raw = sys.stdin.buffer.read(P.MAX_STDIN + 1)
    return handle(raw, scheduled=False, paths=paths)
