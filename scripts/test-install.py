#!/usr/bin/env python3
"""Exercise the stable installer offline with real archives and mocked downloads.

覆盖发布契约：归档根目录内为 peri、逐资产 <asset>.sha256、旧布局与 checksums.txt 回退。
"""

import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import unittest


INSTALLER = Path(__file__).resolve().with_name("install.sh")
VERSION_TAG = "agent-v9.9.9"
# latest 选择只发起一次列表查询；失败时不允许跟任何资产下载。
LIST_URL = "https://api.github.com/repos/konghayao/peri/releases?per_page=30"
# 随包 workflow sidecar 的内容身份目录（安装器不解析其值，仅透传布局）。
SIDECAR_ID = "0123456789ab"
# 代理测试用镜像前缀：mock curl 剥离它之后按真实 URL 路由，日志里保留实际请求 URL。
MIRROR_PREFIX = "https://mirror.test/"


class StableInstallerTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="peri-install-test-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.commands = self.root / "commands"
        self.assets = self.root / "assets"
        self.install_dir = self.root / "install with spaces"
        self.download_log = self.root / "downloads.txt"
        self.releases_dir = self.root / "releases"
        for directory in (self.commands, self.assets, self.install_dir,
                          self.releases_dir):
            directory.mkdir()

        self.write_command("uname", """#!/bin/sh
case "$1" in
    -s) printf '%s\\n' "$MOCK_SYSTEM" ;;
    -m) printf '%s\\n' "$MOCK_ARCHITECTURE" ;;
    *) exit 1 ;;
esac
""")
        self.write_command("curl", """#!/bin/sh
url=
output=
while [ "$#" -gt 0 ]; do
    case "$1" in
        -o) shift; output="$1" ;;
        https://*) url="$1" ;;
    esac
    shift
done
printf '%s\\n' "$url" >> "$MOCK_DOWNLOAD_LOG"
# 镜像前缀在断言用的日志之后剥离，路由始终基于真实 URL
case "$url" in
    https://mirror.test/*) url="${url#https://mirror.test/}" ;;
esac
case "$url" in
    https://api.github.com/repos/konghayao/peri/releases?per_page=30)
        /bin/cat "$MOCK_RELEASES_JSON"
        exit 0
        ;;
    https://api.github.com/repos/konghayao/peri/releases?per_page=30\\&page=*)
        page="${url##*page=}"
        page_file="$MOCK_RELEASES_DIR/page-$page.json"
        if [ -f "$page_file" ]; then /bin/cat "$page_file"; else printf '[]\\n'; fi
        exit 0
        ;;
    https://api.github.com/repos/konghayao/peri/releases/tags/*)
        tag="${url##*/releases/tags/}"
        [ -f "$MOCK_RELEASES_DIR/$tag.json" ] || exit 22
        /bin/cat "$MOCK_RELEASES_DIR/$tag.json"
        exit 0
        ;;
    https://api.github.com/*) exit 22 ;;
esac
case "$url" in
    https://github.com/*) ;;
    *) exit 22 ;;
esac
# 只有该 tag 的发布清单里列出的资产 URL 可下载；其他 tag/未发布资产返回 404 等价退出码
grep -qxF "$url" "$MOCK_PUBLISHED" || exit 22
case "$url" in
    *"$MOCK_DOWNLOAD_FAILURE") [ -z "$MOCK_DOWNLOAD_FAILURE" ] || exit 22 ;;
esac
/bin/cp "$MOCK_ASSET_DIR/${url##*/}" "$output"
""")

        self.releases_json = self.root / "releases.json"
        self.published = self.root / "published.txt"
        self.published.write_text("")
        self.environment = {
            **os.environ,
            "PATH": f"{self.commands}{os.pathsep}{os.environ['PATH']}",
            "HOME": str(self.root),
            "TMPDIR": str(self.root),
            "PERI_INSTALL_DIR": str(self.install_dir),
            "PERI_INSTALL_VERSION": VERSION_TAG,
            "PERI_NO_PATH_HINT": "1",
            "MOCK_ASSET_DIR": str(self.assets),
            "MOCK_DOWNLOAD_LOG": str(self.download_log),
            "MOCK_RELEASES_JSON": str(self.releases_json),
            "MOCK_RELEASES_DIR": str(self.releases_dir),
            "MOCK_PUBLISHED": str(self.published),
            "MOCK_SYSTEM": "Linux",
            "MOCK_ARCHITECTURE": "x86_64",
            "MOCK_DOWNLOAD_FAILURE": "",
        }
        self.environment.pop("PERI_INSTALL_PLATFORM", None)
        # 宿主环境的代理变量会改变下载 URL 的断言基准
        self.environment.pop("GITHUB_PROXY", None)
        self.environment.pop("GITHUB_API_PROXY", None)

    def write_command(self, name, contents):
        path = self.commands / name
        path.write_text(contents)
        path.chmod(0o755)

    def release_object(self, tag, entries, draft, prerelease, release_id,
                       key_order="github", body=None):
        """按 GitHub Releases API 的真实字段与 pretty-printed 形态构造 release 对象。

        key_order 可重排顶层键（sorted/reversed），用于验证安装器按对象边界解析、
        与 JSON 键顺序无关。body 内含花括号与伪装字段文本，确保只认对象层级真实键。
        body 可覆盖默认发布说明，用于验证字符串内的伪装字段不影响解析。
        """
        created_at = "2026-12-03T00:00:00Z"
        assets = []
        for index, entry in enumerate(entries, start=1):
            assets.append({
                "url": f"https://api.github.com/repos/konghayao/peri/releases/assets/{release_id * 100 + index}",
                "id": release_id * 100 + index,
                "node_id": f"RA_{release_id}_{index}",
                "name": entry["name"],
                "label": "",
                "uploader": {
                    "login": "github-actions[bot]",
                    "id": 41898282,
                    "node_id": "MDM6Qm90NDE4OTgyODI=",
                    "type": "Bot",
                    "site_admin": False,
                },
                "content_type": "application/octet-stream",
                "state": "uploaded",
                "size": 1024,
                "download_count": 1,
                "created_at": created_at,
                "updated_at": created_at,
                "browser_download_url": entry["browser_download_url"],
            })
        release = {
            "url": f"https://api.github.com/repos/konghayao/peri/releases/{release_id}",
            "assets_url": f"https://api.github.com/repos/konghayao/peri/releases/{release_id}/assets",
            "upload_url": f"https://uploads.github.com/repos/konghayao/peri/releases/{release_id}/assets{{?name,label}}",
            "html_url": f"https://github.com/konghayao/peri/releases/tag/{tag}",
            "id": release_id,
            "author": {
                "login": "github-actions[bot]",
                "id": 41898282,
                "node_id": "MDM6Qm90NDE4OTgyODI=",
                "type": "Bot",
                "site_admin": False,
            },
            "node_id": f"RE_{release_id}",
            "tag_name": tag,
            "target_commitish": "main",
            "name": tag,
            "draft": draft,
            "prerelease": prerelease,
            "created_at": created_at,
            "published_at": None if draft else created_at,
            "assets": assets,
            "tarball_url": f"https://api.github.com/repos/konghayao/peri/tarball/{tag}",
            "zipball_url": f"https://api.github.com/repos/konghayao/peri/zipball/{tag}",
            "body": ('Notes: {"tag_name": "agent-v0.0.1", "prerelease": true} \\n done'
                     if body is None else body),
        }
        if key_order == "sorted":
            return {key: release[key] for key in sorted(release)}
        if key_order == "reversed":
            return {key: release[key] for key in reversed(list(release))}
        return release

    def write_release_list(self, releases, key_order="github", compact=False,
                           bodies=None):
        """releases: [(tag, assets, draft, prerelease)]，顺序即 API 返回顺序。

        assets 为 [(资产名, 是否随发布附带)]；列表接口与按 tag 查询分别落到
        releases.json 与 releases/<tag>.json，未附带的资产下载返回 404。
        compact=True 时列表响应压缩为单行（模拟会改写 JSON 的代理）。
        bodies 按 tag 覆盖发布说明，用于验证 body 字符串不参与结构解析。
        """
        objects = []
        published = []
        for release_id, (tag, assets, draft, prerelease) in enumerate(releases, start=1):
            entries = []
            for name, is_published in assets:
                if not is_published:
                    continue
                url = f"https://github.com/konghayao/peri/releases/download/{tag}/{name}"
                entries.append({"name": name, "browser_download_url": url})
                published.append(url)
            objects.append(self.release_object(
                tag, entries, draft, prerelease, release_id, key_order=key_order,
                body=(bodies or {}).get(tag)))
        if compact:
            self.releases_json.write_text(json.dumps(objects, separators=(",", ":")))
        else:
            self.releases_json.write_text(json.dumps(objects, indent=2) + "\n")
        for obj in objects:
            (self.releases_dir / f"{obj['tag_name']}.json").write_text(
                json.dumps(obj, indent=2) + "\n"
            )
        self.published.write_text("".join(f"{url}\n" for url in published))

    def write_release_pages(self, pages, key_order="github"):
        """pages: [[(tag, assets, draft, prerelease), ...], ...] 模拟 GitHub 分页。

        第一页写入列表桩 releases.json，后续页写入 releases/page-<N>.json；
        每一页里的 release 仍可按 tag 单独查询。
        """
        page_objects = []
        published = []
        release_id = 0
        for releases in pages:
            objects = []
            for tag, assets, draft, prerelease in releases:
                release_id += 1
                entries = []
                for name, is_published in assets:
                    if not is_published:
                        continue
                    url = f"https://github.com/konghayao/peri/releases/download/{tag}/{name}"
                    entries.append({"name": name, "browser_download_url": url})
                    published.append(url)
                objects.append(self.release_object(
                    tag, entries, draft, prerelease, release_id, key_order=key_order))
            page_objects.append(objects)
        self.releases_json.write_text(json.dumps(page_objects[0], indent=2) + "\n")
        for page_index, objects in enumerate(page_objects[1:], start=2):
            (self.releases_dir / f"page-{page_index}.json").write_text(
                json.dumps(objects, indent=2) + "\n"
            )
        for objects in page_objects:
            for obj in objects:
                (self.releases_dir / f"{obj['tag_name']}.json").write_text(
                    json.dumps(obj, indent=2) + "\n"
                )
        self.published.write_text("".join(f"{url}\n" for url in published))

    def write_release(self, assets, tag=VERSION_TAG, draft=False, prerelease=False):
        """单 release：列表接口与按 tag 查询都只看到该 release。"""
        self.write_release_list([(tag, assets, draft, prerelease)])

    def make_archive(self, platform="linux-x86_64", member="peri", exit_code=0,
                     sidecar=True):
        archive = self.assets / f"peri-{platform}.tar.gz"
        payload = f"#!/bin/sh\nprintf 'peri fixture\\n'\nexit {exit_code}\n".encode()
        with tarfile.open(archive, "w:gz") as package:
            info = tarfile.TarInfo(member)
            info.mode = 0o755
            info.size = len(payload)
            package.addfile(info, io.BytesIO(payload))
            if sidecar:
                for entry in (f"peri-resources/workflow/{SIDECAR_ID}/package.json",
                              f"peri-resources/workflow/{SIDECAR_ID}/dist/peri-workflow.js"):
                    payload_entry = b"{}" if entry.endswith(".json") else b"// fixture\n"
                    info = tarfile.TarInfo(entry)
                    info.size = len(payload_entry)
                    package.addfile(info, io.BytesIO(payload_entry))
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        (self.assets / f"{archive.name}.sha256").write_text(
            f"{digest}  {archive.name}\n"
        )
        return archive, payload

    def run_installer(self):
        return subprocess.run(["/bin/bash", str(INSTALLER)], env=self.environment,
                              stdin=subprocess.DEVNULL, text=True,
                              capture_output=True, timeout=30)

    def installed_binary(self, tag=VERSION_TAG):
        return self.install_dir / tag / "peri"

    def assert_install_succeeded(self, result, payload, tag=VERSION_TAG):
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        binary = self.installed_binary(tag)
        self.assertEqual(binary.read_bytes(), payload)
        self.assertTrue(os.access(binary, os.X_OK))
        link = self.install_dir / "peri"
        self.assertTrue(link.is_symlink())
        # macOS 上 TMPDIR 是 /var → /private/var 的符号链接，两侧都取解析后的路径
        self.assertEqual(link.resolve(), binary.resolve())
        self.assertEqual(
            (self.install_dir / "current-version.txt").read_text().strip(),
            tag,
        )

    def assert_install_rejected(self, result, tag=VERSION_TAG):
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(self.installed_binary(tag).exists())
        self.assertFalse(list((self.install_dir / tag).glob("*.tar.gz")))

    def assert_not_installed(self, tag):
        self.assertFalse((self.install_dir / tag).exists(), f"{tag} must not be installed")

    def selector_source(self):
        """把安装器里的 select_latest_stable_tag 抽出来单独 source，用于断言退出码。"""
        path = self.root / "selector.sh"
        if not path.exists():
            text = INSTALLER.read_text()
            start = text.index("select_latest_stable_tag() {")
            end = text.index("\n}\n", start) + 3
            path.write_text(text[start:end])
        return path

    def run_selector(self, text):
        """直接执行选择器，返回 (rc, stdout)；rc=2 表示输入不可靠解析。"""
        result = subprocess.run(
            ["/bin/bash", "-c", 'source "$1"; select_latest_stable_tag',
             "selector", str(self.selector_source())],
            input=text, text=True, capture_output=True, timeout=30,
        )
        return result.returncode, result.stdout.strip()

    def pretty_list(self, specs):
        """specs: [(tag, draft, prerelease)] → GitHub 风格的 pretty-printed 列表文本。"""
        objects = [self.release_object(tag, [], draft, prerelease, index)
                   for index, (tag, draft, prerelease) in enumerate(specs, start=1)]
        return json.dumps(objects, indent=2) + "\n"

    def assert_list_fails_closed(self, text):
        """畸形列表：选择器 rc=2，安装器拒绝，只发一次列表请求、零资产下载、无安装目录。"""
        rc, output = self.run_selector(text)
        self.assertEqual(rc, 2, f"selector must fail closed (rc=2):\n{text[:600]}")
        self.assertEqual(output, "")
        self.releases_json.write_text(text)
        self.download_log.write_text("")
        self.environment.pop("PERI_INSTALL_VERSION", None)
        result = self.run_installer()
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("Could not parse", result.stderr)
        self.assertNotIn("No stable agent release found", result.stderr)
        downloads = [url for url in self.download_log.read_text().splitlines() if url]
        self.assertEqual(downloads, [LIST_URL], downloads)
        self.assertEqual(list(self.install_dir.iterdir()), [])

    def malformed_list_fixtures(self):
        """按第 2 轮验证矩阵构造畸形响应；每一条都必须 fail-closed（rc=2）。"""
        one = self.pretty_list([("agent-v9.9.10", False, False)])
        many = self.pretty_list([
            ("agent-v9.9.12", True, False),
            ("agent-v9.9.11", False, True),
            ("agent-v9.9.10", False, False),
        ])
        objects = json.loads(many)
        tag_line = next(line for line in one.splitlines() if '"tag_name"' in line)
        draft_line = next(line for line in one.splitlines() if '"draft"' in line)
        prerelease_line = next(line for line in one.splitlines() if '"prerelease"' in line)
        no_tag = one.replace(tag_line + "\n", "", 1)
        return {
            "blank_tag": self.pretty_list([("  ", False, False)]),
            "null_element": "[null]",
            "string_element": '["gateway timeout"]',
            "trailing_comma": one[:one.rfind("]")] + ",]",
            "missing_comma": many.replace("\n  },\n  {", "\n  }\n  {", 1),
            # 压缩单行 / 对象同行开合：无法按行确定对象边界
            "compact_all": json.dumps(objects, separators=(",", ":")),
            "same_line_object": "[\n" + ",\n".join(
                json.dumps(obj, separators=(",", ":")) for obj in objects) + "\n]\n",
            # 顶层数组被截断或括号不平衡（半截对象、缺失/多余中括号）
            "truncated_mid_object": many[: len(many) // 2],
            "truncated_after_object": many[: many.rfind("}") + 1] + "\n",
            "truncated_after_object_comma": many[: many.rfind("}") + 1] + ",\n",
            "missing_close_bracket": many[: many.rfind("}") + 1] + "\n",
            "truncated_array_only": "[\n",
            "extra_close_bracket": many + "]\n",
            "extra_open_bracket": "[\n" + many,
            "missing_open_bracket": many.replace("[", "", 1),
            "extra_close_brace": many[: many.rfind("}") + 1] + "}\n",
            "missing_close_brace": many[: many.rfind("}")] + many[many.rfind("}") + 1:],
            # 顶层不是 releases 数组
            "single_object": json.dumps(objects[0], indent=2) + "\n",
            "nested_array": json.dumps([objects], indent=2) + "\n",
            "jsonl": "\n".join(json.dumps(obj, indent=2) for obj in objects) + "\n",
            "outer_wrapper_releases": json.dumps({"releases": objects}, indent=2) + "\n",
            "outer_wrapper_data": json.dumps({"data": objects}, indent=2) + "\n",
            # 对象层级字段缺失/重复/非法/跨行
            "missing_draft": one.replace(draft_line + "\n", "", 1),
            "missing_prerelease": one.replace(prerelease_line + "\n", "", 1),
            "duplicate_draft": one.replace(
                draft_line + "\n", draft_line + "\n" + draft_line + "\n", 1),
            "duplicate_tag": one.replace(
                tag_line + "\n", tag_line + "\n" + tag_line + "\n", 1),
            "invalid_bool_string": one.replace('"draft": false', '"draft": "false"', 1),
            "invalid_bool_null": one.replace('"draft": false', '"draft": null', 1),
            "invalid_bool_number": one.replace('"draft": false', '"draft": 0', 1),
            "tag_value_next_line": one.replace(
                tag_line, '    "tag_name":\n      "agent-v9.9.10",', 1),
            "unbalanced_quote": one.replace('"agent-v9.9.10"', "agent-v9.9.10", 1),
            "field_on_open_line": no_tag.replace(
                "{\n", "{ " + tag_line.strip() + "\n", 1),
        }

    def test_release_layout_installs(self):
        archive, payload = self.make_archive()
        self.write_release([(archive.name, True), (f"{archive.name}.sha256", True)])
        result = self.run_installer()
        self.assert_install_succeeded(result, payload)
        self.assertIn(archive.name, self.download_log.read_text())
        self.assertIn(f"{archive.name}.sha256", self.download_log.read_text())

    def test_release_sidecar_resources_are_extracted(self):
        archive, payload = self.make_archive()
        self.write_release([(archive.name, True), (f"{archive.name}.sha256", True)])
        result = self.run_installer()
        self.assert_install_succeeded(result, payload)
        base = self.install_dir / VERSION_TAG / "peri-resources" / "workflow" / SIDECAR_ID
        self.assertEqual((base / "package.json").read_text(), "{}")
        self.assertTrue((base / "dist" / "peri-workflow.js").is_file())

    def test_platform_matrix(self):
        for system, architecture, platform in [
            ("Darwin", "x86_64", "macos-x86_64"),
            ("Darwin", "arm64", "macos-aarch64"),
            ("Linux", "amd64", "linux-x86_64"),
            ("Linux", "aarch64", "linux-aarch64"),
            ("Linux", "riscv64", "linux-riscv64"),
        ]:
            with self.subTest(platform=platform):
                archive, payload = self.make_archive(platform)
                self.write_release([(archive.name, True), (f"{archive.name}.sha256", True)])
                self.environment.update(MOCK_SYSTEM=system,
                                        MOCK_ARCHITECTURE=architecture)
                result = self.run_installer()
                self.assert_install_succeeded(result, payload)
                self.assertIn(archive.name, self.download_log.read_text())

    def test_latest_release_resolution(self):
        archive, payload = self.make_archive()
        self.write_release([(archive.name, True), (f"{archive.name}.sha256", True)])
        self.environment.pop("PERI_INSTALL_VERSION")
        result = self.run_installer()
        self.assert_install_succeeded(result, payload)

    def latest_assets(self, archive):
        return [(archive.name, True), (f"{archive.name}.sha256", True)]

    def test_newest_prerelease_is_ignored(self):
        # GitHub 列表按 created_at 倒序且含 prerelease：rc 排在最前仍必须被忽略；
        # 剩余 stable 中按数值比较选 9.9.10（字符串比较会错选 9.9.9）。
        archive, payload = self.make_archive()
        assets = self.latest_assets(archive)
        self.write_release_list([
            ("agent-v9.9.11-rc.1", assets, False, True),
            ("peri-sandbox-v0.2.0", [], False, False),
            ("agent-v9.9.10", assets, False, False),
            ("agent-v9.9.9", assets, False, False),
        ])
        self.environment.pop("PERI_INSTALL_VERSION")
        result = self.run_installer()
        self.assert_not_installed("agent-v9.9.11-rc.1")
        self.assert_install_succeeded(result, payload, tag="agent-v9.9.10")
        downloads = self.download_log.read_text()
        self.assertIn("/releases/tags/agent-v9.9.10", downloads)
        self.assertNotIn("agent-v9.9.11-rc.1", downloads)

    def test_key_order_does_not_matter(self):
        # 代理可能把 JSON 重新序列化为 pretty 但键顺序改变（sort_keys / reversed）：
        # draft/prerelease 出现在 tag_name 之前时，仍须按对象边界结算。使用纯 x.y.z
        # tag（agent-v9.9.11 标记 prerelease）隔离键顺序问题，避免被后缀过滤掩盖。
        archive, payload = self.make_archive()
        assets = self.latest_assets(archive)
        releases = [
            ("agent-v9.9.12", assets, True, False),
            ("agent-v9.9.11", assets, False, True),
            ("agent-v9.9.10", assets, False, False),
            ("agent-v9.9.9", assets, False, False),
        ]
        self.environment.pop("PERI_INSTALL_VERSION")
        for key_order in ("sorted", "reversed"):
            with self.subTest(key_order=key_order):
                self.download_log.write_text("")
                self.write_release_list(releases, key_order=key_order)
                result = self.run_installer()
                self.assert_not_installed("agent-v9.9.12")
                self.assert_not_installed("agent-v9.9.11")
                self.assert_install_succeeded(result, payload, tag="agent-v9.9.10")
                downloads = self.download_log.read_text()
                self.assertIn("/releases/tags/agent-v9.9.10", downloads)
                for ignored in ("agent-v9.9.12", "agent-v9.9.11"):
                    self.assertNotIn(f"/releases/tags/{ignored}", downloads)

    def test_compact_json_is_rejected(self):
        # 压缩单行无法按行可靠解析：必须 fail-closed（报错、零资产下载、无安装），
        # 不能默认取第一个 release。
        archive, _ = self.make_archive()
        assets = self.latest_assets(archive)
        self.write_release_list([
            ("agent-v9.9.10", assets, False, False),
            ("agent-v5.6.3", assets, False, False),
        ], compact=True)
        self.environment.pop("PERI_INSTALL_VERSION")
        result = self.run_installer()
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("Could not parse", result.stderr)
        downloads = [line for line in self.download_log.read_text().splitlines() if line]
        self.assertTrue(downloads, "expected the release list request")
        for url in downloads:
            self.assertIn("api.github.com", url)
        self.assertEqual(list(self.install_dir.iterdir()), [])

    def test_malformed_release_lists_fail_closed(self):
        # 第 2 轮验证矩阵的畸形输入：选择器必须 rc=2，安装器不得下载资产或创建安装目录。
        for name, text in self.malformed_list_fixtures().items():
            with self.subTest(case=name):
                self.assert_list_fails_closed(text)

    def test_raw_newline_body_cannot_inject_release_fields(self):
        # 非法 JSON：body 字符串含裸换行，换行后的 "prerelease"/"draft": false 伪装成
        # 对象字段。若按行取字段，会把 prerelease/draft 当 stable 安装（v9.9.11/v9.9.12）。
        for name, tag, draft, prerelease, omit, fake_field, fake_value in (
            ("raw_body_missing_prerelease", "agent-v9.9.11", False, True,
             "prerelease", "prerelease", "false"),
            ("raw_body_missing_draft", "agent-v9.9.12", True, False,
             "draft", "draft", "false"),
            ("raw_body_real_prerelease", "agent-v9.9.11", False, True,
             None, "prerelease", "false"),
        ):
            with self.subTest(case=name):
                injected = self.release_object(tag, [], draft, prerelease, 1)
                injected["body"] = "PLACEHOLDER"
                if omit:
                    injected.pop(omit)
                baseline = self.release_object("agent-v9.9.10", [], False, False, 2)
                text = json.dumps([injected, baseline], indent=2) + "\n"
                body_line = next(line for line in text.splitlines()
                                 if '"body": "PLACEHOLDER"' in line)
                raw = f'    "body": "notes\n      "{fake_field}": {fake_value}\n      done",'
                self.assert_list_fails_closed(text.replace(body_line, raw, 1))

    def test_body_text_is_not_parsed_as_release_fields(self):
        # 合法 JSON 的 body 含括号、转义引号与伪装字段：仍须按对象真实字段选 9.9.10
        archive, payload = self.make_archive()
        assets = self.latest_assets(archive)
        body = ('Notes: { } [ ] "tag_name": "agent-v0.0.1", "draft": true, '
                '"prerelease": true, \\n "q": "a\\"b", "bs": "c\\\\d"')
        self.write_release_list([
            ("agent-v9.9.12", assets, True, False),
            ("agent-v9.9.11", assets, False, True),
            ("agent-v9.9.10", assets, False, False),
        ], bodies={"agent-v9.9.12": body, "agent-v9.9.11": body, "agent-v9.9.10": body})
        self.environment.pop("PERI_INSTALL_VERSION")
        result = self.run_installer()
        self.assert_install_succeeded(result, payload, tag="agent-v9.9.10")
        downloads = self.download_log.read_text()
        self.assertIn("/releases/tags/agent-v9.9.10", downloads)
        self.assertNotIn("agent-v9.9.11", downloads)

    def test_empty_array_reports_no_stable(self):
        # [] 是结构合法的列表：rc=1（No stable），不能误判成解析失败（rc=2）
        rc, output = self.run_selector("[]\n")
        self.assertEqual(rc, 1)
        self.assertEqual(output, "")
        self.releases_json.write_text("[]\n")
        self.environment.pop("PERI_INSTALL_VERSION")
        result = self.run_installer()
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("No stable agent release found", result.stderr)
        downloads = [url for url in self.download_log.read_text().splitlines() if url]
        self.assertEqual(downloads, [LIST_URL], downloads)
        self.assertEqual(list(self.install_dir.iterdir()), [])

    def test_non_semver_or_suffixed_tags_are_never_latest(self):
        # latest 自动选择只接受严格 agent-vX.Y.Z：rc/带后缀、两段、四段一律跳过，
        # 即便 GitHub 没有把它们标记为 prerelease/draft。
        archive, payload = self.make_archive()
        assets = self.latest_assets(archive)
        ignored = [
            "agent-v4.6.5-rc-langfuse.2",
            "agent-v9.9.9-langfuse",
            "agent-v10.0",
            "agent-v10.0.0.1",
        ]
        self.write_release_list([
            ("agent-v4.6.5-rc-langfuse.2", assets, False, True),
            ("agent-v9.9.9-langfuse", assets, False, False),
            ("agent-v10.0", assets, False, False),
            ("agent-v10.0.0.1", assets, False, False),
            ("agent-v5.6.2", assets, False, False),
            ("agent-v5.6.3", assets, False, False),
        ])
        self.environment.pop("PERI_INSTALL_VERSION")
        result = self.run_installer()
        self.assert_install_succeeded(result, payload, tag="agent-v5.6.3")
        downloads = self.download_log.read_text()
        self.assertIn("/releases/tags/agent-v5.6.3", downloads)
        for tag in ignored:
            self.assertNotIn(f"/releases/tags/{tag}", downloads)
            self.assert_not_installed(tag)

    def test_highest_stable_wins_regardless_of_list_order(self):
        archive, payload = self.make_archive()
        assets = self.latest_assets(archive)
        self.environment.pop("PERI_INSTALL_VERSION")
        for order in (
            ["agent-v5.6.2", "agent-v5.6.3", "agent-v9.9.10"],
            ["agent-v9.9.10", "agent-v5.6.3", "agent-v5.6.2"],
            ["agent-v5.6.3", "agent-v1.17", "agent-v9.9.10", "agent-v5.6.2"],
        ):
            with self.subTest(order=order):
                self.download_log.write_text("")
                self.write_release_list([(tag, assets, False, False) for tag in order])
                result = self.run_installer()
                self.assert_install_succeeded(result, payload, tag="agent-v9.9.10")
                downloads = self.download_log.read_text()
                self.assertIn("/releases/tags/agent-v9.9.10", downloads)
                self.assertNotIn("agent-v5.6", downloads)

    def test_second_page_higher_stable_wins(self):
        # 第一页凑满 30 条（较低稳定版 + 无关发布），更高稳定版只在第二页：
        # 只看第一页会安装旧版本，必须继续翻页并跨页比较。
        archive, payload = self.make_archive()
        assets = self.latest_assets(archive)
        page_one = [
            (f"peri-sandbox-v0.0.{index}", [], False, False)
            for index in range(29)
        ] + [("agent-v5.6.2", assets, False, False)]
        self.write_release_pages([
            page_one,
            [("agent-v9.9.10", assets, False, False)],
        ])
        self.environment.pop("PERI_INSTALL_VERSION")
        result = self.run_installer()
        self.assert_install_succeeded(result, payload, tag="agent-v9.9.10")
        downloads = self.download_log.read_text()
        self.assertIn("page=2", downloads)
        self.assertIn("/releases/tags/agent-v9.9.10", downloads)
        self.assert_not_installed("agent-v5.6.2")

    def test_same_page_preserves_decimal_precision_and_first_equal_tag(self):
        for component in range(3):
            with self.subTest(component=component):
                tags = []
                for digits in ("9007199254740992", "9007199254740993", "09007199254740993"):
                    parts = ["1", "2", "3"]
                    parts[component] = digits
                    tags.append("agent-v" + ".".join(parts))
                data = self.pretty_list([(tag, False, False) for tag in tags])
                self.assertEqual(self.run_selector(data), (0, tags[1]))

    def powershell_select(self, pages):
        # 截在 tag 查询处，覆盖真实的请求包装、空数组、翻页与选版，不下载资产。
        source = INSTALLER.with_suffix(".ps1").read_text(encoding="utf-8")
        source, main, _ = source.rpartition("\nMain\n")
        self.assertTrue(main)
        fixture = self.root / "mock-install.ps1"
        for index, page in enumerate(pages, 1):
            if page is not None:
                (self.root / f"{index}.json").write_text(json.dumps(page))
        fixture.write_text(source + r"""
function Invoke-RestMethod {
    param($Uri, $Headers, $ErrorAction)
    if ($Uri -match '/tags/(.+)$') {
        Write-Host "selected=$($Matches[1])"
        exit 0
    }
    $page = if ($Uri -match '&page=(\d+)') { $Matches[1] } else { '1' }
    $path = Join-Path $PSScriptRoot "$page.json"
    if (-not (Test-Path $path)) { throw "offline page unavailable" }
    $items = Get-Content -Raw $path | ConvertFrom-Json -NoEnumerate
    return ,$items
}
function Invoke-WebRequest { throw "unexpected download" }
Main
""", encoding="utf-8-sig")
        env = {**os.environ, "PERI_INSTALL_PLATFORM": "windows-x86_64",
               "PERI_INSTALL_DIR": str(self.install_dir)}
        for key in ("PERI_INSTALL_VERSION", "GITHUB_TOKEN", "GITHUB_API_PROXY", "GITHUB_PROXY"):
            env.pop(key, None)
        return subprocess.run(
            ["pwsh", "-NoProfile", "-NonInteractive", "-File", str(fixture)],
            text=True, capture_output=True, env=env, timeout=30,
        )

    @unittest.skipUnless(shutil.which("pwsh"), "requires PowerShell")
    def test_powershell_large_versions_and_empty_final_page(self):
        tags = ["agent-v1.0.0", "agent-v2147483648.9007199254740992.0",
                "agent-v2147483648.9007199254740993.0"]
        page = [{"tag_name": tag, "draft": False, "prerelease": False} for tag in tags]
        result = self.powershell_select([page * 10, []])
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("selected=" + tags[-1], result.stdout)

    @unittest.skipUnless(shutil.which("pwsh"), "requires PowerShell")
    def test_powershell_unavailable_later_page_rejects_partial_candidates(self):
        page = [{"tag_name": VERSION_TAG, "draft": False, "prerelease": False}] * 30
        result = self.powershell_select([page, None])
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("page 2", result.stdout)
        self.assertNotIn("selected=", result.stdout)

    @unittest.skipUnless(shutil.which("pwsh"), "requires PowerShell")
    def test_powershell_rejects_malformed_success_after_full_page(self):
        release = {"tag_name": VERSION_TAG, "draft": False, "prerelease": False}
        for body in (release, "gateway timeout", [None], [[release]], [{"tag_name": VERSION_TAG}],
                     [{**release, "draft": "false"}]):
            with self.subTest(body=body):
                result = self.powershell_select([[release] * 30, body])
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn("Invalid release", result.stdout)
                self.assertNotIn("selected=", result.stdout)

    @unittest.skipUnless(shutil.which("pwsh"), "requires PowerShell")
    def test_powershell_empty_first_page_is_not_a_network_error(self):
        result = self.powershell_select([[]])
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("No stable agent release found", result.stdout)
        self.assertNotIn("unreachable", result.stdout)

    def test_huge_version_component_never_wraps_across_pages(self):
        # 一个超大数字分量在 `10#` 算术里会回绕成负数，从而错误地被下一页的
        # 9.9.10 覆盖。跨页比较必须按十进制字符串（长度 → 字典序）。
        archive, payload = self.make_archive()
        assets = self.latest_assets(archive)
        huge = "agent-v9223372036854775808.0.0"
        page_one = [
            (f"peri-sandbox-v0.0.{index}", [], False, False)
            for index in range(29)
        ] + [(huge, assets, False, False)]
        self.write_release_pages([
            page_one,
            [("agent-v9.9.10", assets, False, False)],
        ])
        self.environment.pop("PERI_INSTALL_VERSION")
        result = self.run_installer()
        self.assert_install_succeeded(result, payload, tag=huge)
        downloads = self.download_log.read_text()
        self.assertIn("page=2", downloads)
        self.assertIn(f"/releases/tags/{huge}", downloads)
        self.assert_not_installed("agent-v9.9.10")

    def test_eleventh_page_stable_is_selected(self):
        # 前 10 页都只有无关稳定版，合法稳定版只在第 11 页：固定 10 页上限会漏选。
        archive, payload = self.make_archive()
        assets = self.latest_assets(archive)
        pages = [
            [
                (f"peri-sandbox-v0.0.{page * 30 + index}", [], False, False)
                for index in range(30)
            ]
            for page in range(10)
        ]
        pages.append([("agent-v9.9.10", assets, False, False)])
        self.write_release_pages(pages)
        self.environment.pop("PERI_INSTALL_VERSION")
        result = self.run_installer()
        self.assert_install_succeeded(result, payload, tag="agent-v9.9.10")
        downloads = self.download_log.read_text()
        self.assertIn("page=11", downloads)
        self.assertIn("/releases/tags/agent-v9.9.10", downloads)

    def test_first_page_without_stable_continues_to_next_page(self):
        # 第一页没有任何合法稳定版（全是 prerelease），第二页才有：不能提前报错。
        archive, payload = self.make_archive()
        assets = self.latest_assets(archive)
        page_one = [
            (f"agent-v9.9.{index}-rc.1", assets, False, True)
            for index in range(30)
        ]
        self.write_release_pages([
            page_one,
            [("agent-v5.6.3", assets, False, False)],
        ])
        self.environment.pop("PERI_INSTALL_VERSION")
        result = self.run_installer()
        self.assert_install_succeeded(result, payload, tag="agent-v5.6.3")
        downloads = self.download_log.read_text()
        self.assertIn("page=2", downloads)
        self.assertIn("/releases/tags/agent-v5.6.3", downloads)

    def test_draft_is_ignored(self):
        # draft 即便版本最高、且 prerelease=false，也不是可安装的发布
        archive, payload = self.make_archive()
        assets = self.latest_assets(archive)
        self.write_release_list([
            ("agent-v9.9.12", assets, True, False),
            ("agent-v9.9.10", assets, False, False),
        ])
        self.environment.pop("PERI_INSTALL_VERSION")
        result = self.run_installer()
        self.assert_not_installed("agent-v9.9.12")
        self.assert_install_succeeded(result, payload, tag="agent-v9.9.10")
        downloads = self.download_log.read_text()
        self.assertIn("/releases/tags/agent-v9.9.10", downloads)
        self.assertNotIn("agent-v9.9.12", downloads)

    def test_no_stable_release_fails_without_download(self):
        archive, _ = self.make_archive()
        assets = self.latest_assets(archive)
        self.write_release_list([
            ("agent-v9.9.11-rc.1", assets, False, True),
            ("agent-v9.9.12", assets, True, False),
            ("agent-v9.9.13-rc.2", assets, False, True),
        ])
        self.environment.pop("PERI_INSTALL_VERSION")
        result = self.run_installer()
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("No stable agent release found", result.stderr)
        downloads = [line for line in self.download_log.read_text().splitlines() if line]
        self.assertTrue(downloads, "expected the release list request")
        for url in downloads:
            self.assertIn("api.github.com", url)
        self.assertEqual(list(self.install_dir.iterdir()), [])

    def test_pinned_prerelease_still_installs(self):
        # 逃生通道：固定版本路径不筛选 tag，任意后缀版本都能安装，也不查询 API
        tag = "agent-v4.6.5-rc-langfuse.2"
        archive, payload = self.make_archive()
        self.write_release([(archive.name, True), (f"{archive.name}.sha256", True)],
                           tag=tag, prerelease=True)
        self.environment["PERI_INSTALL_VERSION"] = tag
        result = self.run_installer()
        self.assert_install_succeeded(result, payload, tag=tag)
        self.assertNotIn("api.github.com", self.download_log.read_text())

    def test_pinned_version_skips_api(self):
        # 固定版本按发布命名契约直接拼 URL，api.github.com 不必可达
        archive, payload = self.make_archive()
        self.write_release([(archive.name, True), (f"{archive.name}.sha256", True)])
        result = self.run_installer()
        self.assert_install_succeeded(result, payload)
        self.assertNotIn("api.github.com", self.download_log.read_text())

    def test_api_proxy_covers_release_lookup(self):
        archive, payload = self.make_archive()
        self.write_release([(archive.name, True), (f"{archive.name}.sha256", True)])
        self.environment.pop("PERI_INSTALL_VERSION")
        self.environment["GITHUB_API_PROXY"] = f"{MIRROR_PREFIX}https://api.github.com"
        result = self.run_installer()
        self.assert_install_succeeded(result, payload)
        self.assertIn(f"{MIRROR_PREFIX}https://api.github.com/repos/konghayao/peri/releases",
                      self.download_log.read_text())

    def test_download_proxy_covers_asset_and_checksum(self):
        # 固定版本 + 下载代理：除制品与校验和外不产生其他请求，且两者都改写为代理 URL
        archive, payload = self.make_archive()
        self.write_release([(archive.name, True), (f"{archive.name}.sha256", True)])
        self.environment["GITHUB_PROXY"] = f"{MIRROR_PREFIX}https://github.com"
        result = self.run_installer()
        self.assert_install_succeeded(result, payload)
        downloads = [line for line in self.download_log.read_text().splitlines() if line]
        self.assertEqual(len(downloads), 2, downloads)
        for url in downloads:
            self.assertTrue(url.startswith(f"{MIRROR_PREFIX}https://github.com/"), url)

    def test_checksum_entry_not_matching_asset_is_rejected(self):
        archive, _ = self.make_archive()
        self.write_release([(archive.name, True), (f"{archive.name}.sha256", True)])
        checksum = self.assets / f"{archive.name}.sha256"
        for contents in ("invalid\n", f"{'0' * 64}  another-archive.tar.gz\n",
                         f"{'z' * 64}  {archive.name}\n"):
            with self.subTest(contents=contents):
                checksum.write_text(contents)
                self.assert_install_rejected(self.run_installer())

    def test_checksum_mismatch_is_rejected(self):
        archive, _ = self.make_archive()
        self.write_release([(archive.name, True), (f"{archive.name}.sha256", True)])
        (self.assets / f"{archive.name}.sha256").write_text(
            f"{'0' * 64}  {archive.name}\n"
        )
        self.assert_install_rejected(self.run_installer())

    def test_checksums_txt_fallback(self):
        archive, payload = self.make_archive()
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        (self.assets / "checksums.txt").write_text(
            f"{'1' * 64}  peri-macos-aarch64.tar.gz\n{digest}  {archive.name}\n"
        )
        self.write_release([(archive.name, True), ("checksums.txt", True)])
        result = self.run_installer()
        self.assert_install_succeeded(result, payload)
        self.assertIn("checksums.txt", self.download_log.read_text())

    def test_missing_checksum_is_rejected(self):
        archive, _ = self.make_archive()
        self.write_release([(archive.name, True)])
        self.assert_install_rejected(self.run_installer())

    def test_archive_download_failure(self):
        archive, _ = self.make_archive()
        self.write_release([(archive.name, True), (f"{archive.name}.sha256", True)])
        self.environment["MOCK_DOWNLOAD_FAILURE"] = archive.name
        self.assert_install_rejected(self.run_installer())

    def test_legacy_archive_layout_installs(self):
        # ≤ agent-v3.19.x 的发布：归档根目录内是 peri-<platform>，且只有 checksums.txt；
        # 回退分支待旧版本退场后删除。
        archive, payload = self.make_archive(member="peri-linux-x86_64")
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        (self.assets / "checksums.txt").write_text(f"{digest}  {archive.name}\n")
        self.write_release([(archive.name, True), ("checksums.txt", True)])
        result = self.run_installer()
        self.assert_install_succeeded(result, payload)

    def test_unsupported_platform(self):
        self.environment.update(MOCK_SYSTEM="Linux", MOCK_ARCHITECTURE="ppc64le")
        self.assert_install_rejected(self.run_installer())


if __name__ == "__main__":
    unittest.main()
