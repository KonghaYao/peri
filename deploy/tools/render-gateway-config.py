#!/usr/bin/env python3
"""把 upstreams.json 编译成 Respan 的 gateway.toml 与 Peri 的 settings.json。

upstreams.json 是唯一事实源：provider / model / profile 只在那里声明。
两个产物都是生成物，不要手改；改完 upstreams.json（或 gateway.env 里的 key）
后重新运行本脚本即可。gateway 的 --watch 会在约 2 秒内热重载合法的
gateway.toml，settings.json 只在 peri-swarm 启动时读取。

只用 Python 3.12 标准库；容器内以 `python3 /tools/render-gateway-config.py` 运行。
凭据只按 env 名引用，不写进 gateway.toml；`--print` 输出的 settings.json 会把
apiKey 脱敏，只有写入文件时才是真实值，日志与终端里不会出现凭据。

example 里的 `REPLACE-WITH` / `replace-with` 哨兵会被拒绝并报出 JSON 路径，避免
占位模型名被渲染进网关配置、直到第一次真实请求才失败。
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
import tempfile
from urllib.parse import urlparse

DEFAULT_UPSTREAMS = "/work/llm-gateway/upstreams.json"
DEFAULT_ENV_FILE = "/work/llm-gateway/gateway.env"
DEFAULT_GATEWAY_OUT = "/work/llm-gateway/gateway.toml"
DEFAULT_SETTINGS_OUT = "/work/peri-swarm/settings.json"

PROTOCOL_FORMATS = {
    "openai-chat": "openai-chat",
    "anthropic-messages": "anthropic-messages",
    "gemini": "gemini-generate",
}

ID_RE = re.compile(r"^[a-z][a-z0-9_-]*$")
ENV_RE = re.compile(r"^[A-Z][A-Z0-9_]*$")
# example 里的哨兵；只拒绝这两个固定串，不限制合法的上游模型名。
PLACEHOLDER_MARKERS = ("REPLACE-WITH", "replace-with")

CLIENT_KEY_ENV = "LLM_GATEWAY_CLIENT_KEY"
GATEWAY_PROVIDER_ID = "llm-gateway"


class ConfigError(Exception):
    """校验或 I/O 失败；由 main 统一转成中文错误与非零退出。"""


def parse_env_file(path: str) -> dict[str, str]:
    try:
        with open(path, encoding="utf-8") as fh:
            raw_lines = fh.read().splitlines()
    except OSError as exc:
        raise ConfigError(f"无法读取 env 文件 {path}: {exc.strerror or exc}") from exc

    values: dict[str, str] = {}
    for lineno, raw in enumerate(raw_lines, start=1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if "=" not in line:
            raise ConfigError(f"{path} 第 {lineno} 行不是 KEY=VALUE 形式: {line!r}")
        key, value = line.split("=", 1)
        key = key.strip()
        if not key:
            raise ConfigError(f"{path} 第 {lineno} 行缺少键名")
        value = value.strip()
        if len(value) >= 2 and value[0] == value[-1] and value[0] in ("'", '"'):
            value = value[1:-1]
        values[key] = value
    return values


def is_int(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def is_positive_int(value: object) -> bool:
    return is_int(value) and value > 0


def is_nonempty_str(value: object) -> bool:
    return isinstance(value, str) and value.strip() != ""


def is_http_url(value: object) -> bool:
    if not isinstance(value, str):
        return False
    parsed = urlparse(value)
    return parsed.scheme in ("http", "https") and bool(parsed.netloc)


def placeholder_marker(value: object) -> str | None:
    """返回命中的占位哨兵；非字符串或没有哨兵时返回 None。"""
    if not isinstance(value, str):
        return None
    return next((marker for marker in PLACEHOLDER_MARKERS if marker in value), None)


def load_upstreams(path: str) -> dict:
    try:
        with open(path, encoding="utf-8") as fh:
            doc = json.load(fh)
    except OSError as exc:
        raise ConfigError(f"无法读取上游配置 {path}: {exc.strerror or exc}") from exc
    except json.JSONDecodeError as exc:
        raise ConfigError(f"{path} 不是合法 JSON: 第 {exc.lineno} 行: {exc.msg}") from exc
    if not isinstance(doc, dict):
        raise ConfigError(f"{path} 顶层必须是 JSON 对象")
    return doc


def validate(doc: dict, env: dict[str, str]) -> None:
    errors: list[str] = []

    version = doc.get("version")
    if not is_int(version) or version != 1:
        errors.append(f"version 必须是整数 1（当前: {version!r}）")

    if not is_http_url(doc.get("gatewayBaseUrl")):
        errors.append(
            f"gatewayBaseUrl 必须是 http(s) URL（当前: {doc.get('gatewayBaseUrl')!r}）"
        )

    providers = doc.get("providers")
    provider_ids: set[str] = set()
    if not isinstance(providers, list) or not providers:
        errors.append("providers 必须是非空数组")
        providers = []
    for index, provider in enumerate(providers):
        where = f"providers[{index}]"
        if not isinstance(provider, dict):
            errors.append(f"{where} 必须是对象")
            continue
        provider_id = provider.get("id")
        if not isinstance(provider_id, str) or not ID_RE.fullmatch(provider_id):
            errors.append(f"{where}.id 必须匹配 ^[a-z][a-z0-9_-]*$（当前: {provider_id!r}）")
        elif provider_id in provider_ids:
            errors.append(f"{where}.id {provider_id!r} 重复")
        else:
            provider_ids.add(provider_id)

        protocol = provider.get("protocol")
        if protocol not in PROTOCOL_FORMATS:
            allowed = " / ".join(PROTOCOL_FORMATS)
            errors.append(f"{where}.protocol 必须是 {allowed}（当前: {protocol!r}）")

        if not is_http_url(provider.get("endpoint")):
            errors.append(
                f"{where}.endpoint 必须是 http(s) URL（当前: {provider.get('endpoint')!r}）"
            )

        for field in ("id", "endpoint"):
            marker = placeholder_marker(provider.get(field))
            if marker is not None:
                errors.append(
                    f"{where}.{field} 仍是占位值（包含 {marker}）；请替换成真实值"
                )

        credential_env = provider.get("credentialEnv")
        if not isinstance(credential_env, str) or not ENV_RE.fullmatch(credential_env):
            errors.append(
                f"{where}.credentialEnv 必填且必须匹配 ^[A-Z][A-Z0-9_]*$"
                f"（当前: {credential_env!r}）"
            )
        elif not env.get(credential_env):
            errors.append(
                f"{where}.credentialEnv {credential_env!r} 未在 gateway.env 中定义或为空"
            )

    models = doc.get("models")
    model_ids: set[str] = set()
    if not isinstance(models, list) or not models:
        errors.append("models 必须是非空数组")
        models = []
    for index, model in enumerate(models):
        where = f"models[{index}]"
        if not isinstance(model, dict):
            errors.append(f"{where} 必须是对象")
            continue
        model_id = model.get("id")
        if not is_nonempty_str(model_id):
            errors.append(f"{where}.id 必填")
        elif model_id in model_ids:
            errors.append(f"{where}.id {model_id!r} 重复")
        else:
            model_ids.add(model_id)

        provider_id = model.get("provider")
        if not isinstance(provider_id, str) or provider_id not in provider_ids:
            errors.append(
                f"{where}.provider {provider_id!r} 未在 providers 中声明"
            )

        if not is_nonempty_str(model.get("upstreamModel")):
            errors.append(f"{where}.upstreamModel 必填")

        for field in ("id", "upstreamModel"):
            marker = placeholder_marker(model.get(field))
            if marker is not None:
                errors.append(
                    f"{where}.{field} 仍是占位值（包含 {marker}）；请替换成真实值"
                )

    profiles = doc.get("profiles")
    profile_names: set[str] = set()
    if not isinstance(profiles, dict) or not profiles:
        errors.append("profiles 必须是非空对象")
        profiles = {}
    for name, profile in profiles.items():
        where = f"profiles.{name}"
        if not isinstance(name, str) or not ID_RE.fullmatch(name):
            errors.append(f"{where} 的键必须匹配 ^[a-z][a-z0-9_-]*$")
            continue
        profile_names.add(name)
        if not isinstance(profile, dict):
            errors.append(f"{where} 必须是对象")
            continue

        targets = profile.get("targets")
        if not isinstance(targets, list) or not targets:
            errors.append(f"{where}.targets 必须是非空数组")
        else:
            for target_index, target in enumerate(targets):
                if not isinstance(target, str) or target not in model_ids:
                    errors.append(
                        f"{where}.targets[{target_index}] {target!r} 不是已声明的 model id"
                    )

        for field in ("contextWindow", "maxTokens"):
            if field in profile and not is_positive_int(profile[field]):
                errors.append(f"{where}.{field} 必须是正整数（当前: {profile[field]!r}）")

        if "effort" in profile and not is_nonempty_str(profile["effort"]):
            errors.append(f"{where}.effort 必须是非空字符串")

    active_alias = doc.get("activeAlias")
    if not isinstance(active_alias, str) or active_alias not in profile_names:
        declared = ", ".join(sorted(profile_names)) or "无"
        errors.append(
            f"activeAlias {active_alias!r} 必须是 profiles 的键（已声明: {declared}）"
        )

    if not env.get(CLIENT_KEY_ENV):
        errors.append(f"gateway.env 中 {CLIENT_KEY_ENV} 必须存在且非空")

    if errors:
        raise ConfigError("配置校验失败:\n- " + "\n- ".join(errors))


def quote(value: str) -> str:
    """TOML 基本字符串与 JSON 字符串的转义规则一致。"""
    return json.dumps(value, ensure_ascii=False)


def render_gateway(doc: dict) -> str:
    models = {model["id"]: model for model in doc["models"]}
    lines = [
        "# 由 deploy/tools/render-gateway-config.py 生成，不要手改。",
        'listen = "0.0.0.0:8080"',
        'log = "json"',
        "ui = false",
        'shutdown_grace = "30s"',
        'client_keys = [{ name = "peri-swarm", key = "env:LLM_GATEWAY_CLIENT_KEY" }]',
    ]

    for provider in doc["providers"]:
        lines.extend(
            [
                "",
                f"[providers.{provider['id']}]",
                f'formats = [{quote(PROTOCOL_FORMATS[provider["protocol"]])}]',
                f"base_url = {quote(provider['endpoint'])}",
                f"key = {quote('env:' + provider['credentialEnv'])}",
            ]
        )

    for alias, profile in doc["profiles"].items():
        targets = []
        for target_id in profile["targets"]:
            model = models[target_id]
            targets.append(f"{model['provider']}/{model['upstreamModel']}")
        rendered = ", ".join(quote(target) for target in targets)
        lines.extend(["", f"[routes.{alias}]", f"to = [{rendered}]"])

    return "\n".join(lines) + "\n"


def render_settings(doc: dict, env: dict[str, str], *, redact_key: bool = False) -> str:
    profiles: dict[str, dict[str, object]] = {}
    for alias, profile in doc["profiles"].items():
        entry: dict[str, object] = {"provider": GATEWAY_PROVIDER_ID, "model": alias}
        if "maxTokens" in profile:
            entry["max_tokens"] = profile["maxTokens"]
        if "contextWindow" in profile:
            entry["contextWindow"] = profile["contextWindow"]
        if "effort" in profile:
            entry["effort"] = profile["effort"]
        profiles[alias] = entry

    settings = {
        "config": {
            "active_alias": doc["activeAlias"],
            "providers": [
                {
                    "id": GATEWAY_PROVIDER_ID,
                    "type": "openai",
                    "apiKey": "<redacted>" if redact_key else env[CLIENT_KEY_ENV],
                    "baseUrl": doc["gatewayBaseUrl"],
                }
            ],
            "profiles": profiles,
        }
    }
    return json.dumps(settings, ensure_ascii=False, indent=2) + "\n"


def atomic_write(path: str, text: str, mode: int | None = None) -> None:
    directory = os.path.dirname(path) or "."
    try:
        os.makedirs(directory, exist_ok=True)
        fd, tmp_path = tempfile.mkstemp(
            dir=directory, prefix=f".{os.path.basename(path)}.", suffix=".tmp"
        )
        try:
            with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fh:
                fh.write(text)
                fh.flush()
                os.fsync(fh.fileno())
            if mode is not None:
                os.chmod(tmp_path, mode)
            os.replace(tmp_path, path)
        except BaseException:
            try:
                os.unlink(tmp_path)
            except OSError:
                pass
            raise
    except OSError as exc:
        raise ConfigError(f"写入 {path} 失败: {exc.strerror or exc}") from exc


def apply_owner(path: str) -> None:
    """peri-swarm 以 UID/GID 10001 读取 settings.json；以 root 渲染时直接交给它。"""
    if os.geteuid() != 0:
        return
    try:
        os.chown(path, 10001, 10001)
    except PermissionError:
        print(
            f"提示: 无法把 {path} 的属主改为 10001:10001；"
            "请手工 chown 后再启动 peri-swarm",
            file=sys.stderr,
        )


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="把 upstreams.json 渲染成 gateway.toml 与 settings.json"
    )
    parser.add_argument("--upstreams", default=DEFAULT_UPSTREAMS, help="上游定义 JSON")
    parser.add_argument("--env-file", default=DEFAULT_ENV_FILE, help="凭据 env 文件")
    parser.add_argument("--gateway-out", default=DEFAULT_GATEWAY_OUT, help="gateway.toml 输出路径")
    parser.add_argument("--settings-out", default=DEFAULT_SETTINGS_OUT, help="settings.json 输出路径")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--print", dest="print_only", action="store_true", help="只打印产物，不写文件")
    mode.add_argument("--check", action="store_true", help="只校验，不写文件")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        env = parse_env_file(args.env_file)
        doc = load_upstreams(args.upstreams)
        validate(doc, env)

        gateway_toml = render_gateway(doc)
        settings_json = render_settings(doc, env)

        provider_count = len(doc["providers"])
        model_count = len(doc["models"])
        route_count = len(doc["profiles"])

        if args.check:
            print(
                f"校验通过: providers={provider_count}, models={model_count}, "
                f"routes={route_count}, profiles={route_count}"
            )
            return 0

        if args.print_only:
            print("=== gateway.toml ===")
            print(gateway_toml, end="")
            print("=== settings.json（apiKey 已脱敏）===")
            print(render_settings(doc, env, redact_key=True), end="")
            return 0

        atomic_write(args.gateway_out, gateway_toml, mode=0o644)
        atomic_write(args.settings_out, settings_json, mode=0o600)
        apply_owner(args.settings_out)

        print(
            f"已写入 {args.gateway_out}: providers={provider_count}, "
            f"models={model_count}, routes={route_count}"
        )
        print(
            f"已写入 {args.settings_out}: providers=1, profiles={route_count}"
        )
        return 0
    except ConfigError as exc:
        print(f"错误: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
