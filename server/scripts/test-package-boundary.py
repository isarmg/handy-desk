#!/usr/bin/env python3
import importlib.util
import json
import re
import tomllib
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

SCRIPT=Path(__file__).with_name("package-release.py")
spec=importlib.util.spec_from_file_location("packager",SCRIPT)
module=importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)

class PackageBoundaryTests(unittest.TestCase):
    def test_release_versions_and_schema_identity_remain_consistent(self):
        root=SCRIPT.parents[1]
        workspace=tomllib.loads((root/"Cargo.toml").read_text())
        version=workspace["workspace"]["package"]["version"]
        self.assertRegex(version,r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
        self.assertEqual(workspace["workspace"]["dependencies"]["device-management-protocol"]["path"],"crates/protocol")
        self.assertEqual(tomllib.loads((root/"crates/protocol/Cargo.toml").read_text())["package"]["version"],version)
        packages=tomllib.loads((root/"Cargo.lock").read_text())["package"]
        for name in ("handy-desk-server","device-management-protocol"):
            self.assertEqual([item["version"] for item in packages if item["name"]==name],[version])
        release=json.loads((root/"release.json").read_text())
        web=json.loads((root/"web/package.json").read_text())
        lock=json.loads((root/"web/package-lock.json").read_text())
        for actual in (release["version"],web["version"],lock["version"],lock["packages"][""]["version"]):
            self.assertEqual(actual,version)
        schema=(root/"crates/server/src/database_definition.rs").read_text()
        self.assertEqual(release["schema_revision"],int(re.search(r"SCHEMA_REVISION: i64 = (\d+);",schema)[1]))
        self.assertEqual(release["schema_sha256"],re.search(r'SCHEMA_SHA256: &str = "([0-9a-f]{64})";',schema)[1])

    def create_source(self,parent:Path)->tuple[Path,str]:
        source=parent/"original";source.mkdir()
        subprocess.run(["git","init","--quiet",str(source)],check=True)
        (source/".gitignore").write_text("/web/dist/\n/web/node_modules/\n")
        (source/"web").mkdir()
        (source/"web/main.js").write_text("export const value = 'actual source';\n")
        executable=source/"build";executable.write_text("#!/bin/sh\nexit 0\n");executable.chmod(0o755)
        subprocess.run(["git","-C",str(source),"add","."],check=True)
        self.commit_source(source)
        return source,module.run(["git","rev-parse","HEAD"],cwd=source)

    def commit_source(self,source:Path)->None:
        subprocess.run(["git","-C",str(source),"-c","user.name=Package fixture",
                        "-c","user.email=fixture@example.invalid","commit","--quiet","-m","Own disposable source"],
                       check=True)

    def test_private_current_checkout_has_independent_files_and_local_web_output(self):
        with tempfile.TemporaryDirectory() as temporary:
            parent=Path(temporary);source,revision=self.create_source(parent)
            with patch.object(module,"SOURCE",source):
                private=module.private_source_checkout(parent/"private",revision)
            original=source/"web/main.js";copied=private/"web/main.js"
            self.assertEqual(copied.read_bytes(),original.read_bytes())
            self.assertNotEqual((copied.stat().st_dev,copied.stat().st_ino),
                                (original.stat().st_dev,original.stat().st_ino))
            self.assertEqual(copied.stat().st_nlink,1)
            self.assertEqual((private/"build").stat().st_mode&0o777,0o755)
            distribution=private/"web/dist";distribution.mkdir()
            (distribution/"index.html").write_text("Owned rendered output\n")
            self.assertEqual(distribution.relative_to(private/"web").as_posix(),"dist")
            module.verify_source_checkout(private,revision)
            module.verify_source_checkout(source,revision)
            self.assertFalse((source/"web/dist").exists())
            copied.write_text("Changed private input\n")
            with self.assertRaisesRegex(ValueError,"source changed"):
                module.verify_source_checkout(private,revision)
            self.assertEqual(original.read_text(),"export const value = 'actual source';\n")

    def test_private_checkout_copies_only_the_server_subtree(self):
        with tempfile.TemporaryDirectory() as temporary:
            parent=Path(temporary)
            repository,_=self.create_source(parent)
            source=repository/"server";source.mkdir()
            (source/"Cargo.toml").write_text("[workspace]\n")
            subprocess.run(["git","-C",str(repository),"add","server"],check=True)
            self.commit_source(repository)
            revision=module.run(["git","rev-parse","HEAD"],cwd=repository)
            with patch.object(module,"SOURCE",source):
                private=module.private_source_checkout(parent/"private",revision)
            self.assertEqual(private,parent/"private/server")
            self.assertTrue((private/"Cargo.toml").is_file())
            self.assertFalse((private.parent/"web").exists())

    def test_private_build_rejects_dirty_original_before_creating_checkout(self):
        with tempfile.TemporaryDirectory() as temporary:
            parent=Path(temporary);source,revision=self.create_source(parent)
            (source/"web/main.js").write_text("Uncommitted source\n")
            with patch.object(module,"SOURCE",source):
                with self.assertRaisesRegex(ValueError,"source changed"):
                    module.private_source_checkout(parent/"private",revision)
            self.assertFalse((parent/"private").exists())

    def test_private_build_requires_current_exact_source_revision(self):
        with tempfile.TemporaryDirectory() as temporary:
            parent=Path(temporary);source,revision=self.create_source(parent)
            (source/"web/main.js").write_text("New committed input\n")
            subprocess.run(["git","-C",str(source),"add","."],check=True);self.commit_source(source)
            with patch.object(module,"SOURCE",source):
                with self.assertRaisesRegex(ValueError,"source changed"):
                    module.private_source_checkout(parent/"private",revision)
                with self.assertRaisesRegex(ValueError,"exact current"):
                    module.private_source_checkout(parent/"private","main")
            self.assertFalse((parent/"private").exists())

    def test_private_build_rejects_committed_links_before_checkout(self):
        with tempfile.TemporaryDirectory() as temporary:
            parent=Path(temporary);source,_=self.create_source(parent)
            (source/"linked-input").symlink_to("web/main.js")
            subprocess.run(["git","-C",str(source),"add","linked-input"],check=True);self.commit_source(source)
            revision=module.run(["git","rev-parse","HEAD"],cwd=source)
            with patch.object(module,"SOURCE",source):
                with self.assertRaisesRegex(ValueError,"unsupported paths or links"):
                    module.private_source_checkout(parent/"private",revision)
            self.assertFalse((parent/"private").exists())

    def test_package_retains_original_repository_license(self):
        with tempfile.TemporaryDirectory() as temporary:
            staged=Path(temporary)
            module.stage_original_notices(staged)
            self.assertEqual((staged/"LICENSE").read_bytes(),(module.SOURCE/"LICENSE-APACHE").read_bytes())

    def test_dirty_or_foreign_installer_sources_fail_before_execution(self):
        with tempfile.TemporaryDirectory() as temporary:
            parent=Path(temporary)
            source,_=self.create_source(parent)
            with self.assertRaises(ValueError):module.pinned_installer(source)
            installer=source/'tools/installer'
            (installer/'scripts').mkdir(parents=True)
            marker=parent/'verifier-executed'
            verifier=installer/'scripts/verify-foundation.py'
            verifier.write_text('from pathlib import Path\nPath('+repr(str(marker))+').touch()\n')
            with self.assertRaisesRegex(ValueError,'source changed'):module.pinned_installer(source)
            self.assertFalse(marker.exists())
            subprocess.run(['git','-C',str(source),'add','.'],check=True)
            self.commit_source(source)
            self.assertEqual(module.pinned_installer(source),installer)
            self.assertTrue(marker.exists())
            marker.unlink()
            verifier.write_text(verifier.read_text()+'# changed source\n')
            with self.assertRaisesRegex(ValueError,'source changed'):module.pinned_installer(source)
            self.assertFalse(marker.exists())

    def test_build_transport_configuration_is_kept_without_repository_tokens(self):
        inherited={'XSSI_REPOSITORY_TOKEN':'fixture-read-only-token',
                   'HTTPS_PROXY':'http://proxy.example.invalid','SSL_CERT_FILE':'/fixture/trust.pem'}
        with patch.dict(module.os.environ,inherited,clear=True):
            environment=module.build_environment()
            self.assertNotIn('XSSI_REPOSITORY_TOKEN',environment)
            self.assertEqual(environment['HTTPS_PROXY'],inherited['HTTPS_PROXY'])
            self.assertEqual(environment['SSL_CERT_FILE'],inherited['SSL_CERT_FILE'])

    def test_build_and_fetch_children_do_not_receive_signing_authority(self):
        secrets={"XSSI_SIGNING_KEY":"/private/fixture-signing.pem",
                 "XSSI_SIGNING_KEY_PEM":"fixture-private-pem",
                 "XSSI_PACKAGE_SIGNING_KEY":"fixture-package-pem",
                 "PACKAGE_SIGNING_KEY":"fixture-step-pem",
                 "RELEASE_SIGNING_KEY_PEM":"fixture-release-pem",
                 "XSSC_SIGNING_KEY_PEM":"fixture-upgrader-pem"}
        trust={"HTTPS_PROXY":"http://fixture-proxy.invalid",
               "SSL_CERT_FILE":"/fixture/trust.pem",
               "REQUESTS_CA_BUNDLE":"/fixture/requests.pem",
               "NODE_EXTRA_CA_CERTS":"/fixture/node.pem"}
        with patch.dict(module.os.environ,{**secrets,**trust},clear=True):
            environments=[module.build_environment()]
            with patch.object(module.subprocess,"run") as child:
                child.return_value.stdout="fixture build output"
                module.run(["cargo","build"])
                environments.append(child.call_args.kwargs["env"])
            for environment in environments:
                self.assertTrue(set(secrets).isdisjoint(environment))
                self.assertEqual({name:environment[name] for name in trust},trust)

    def test_staged_server_rejects_replaced_build_bytes_or_a_foreign_receipt(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);binary=root/"server";staged=root/"staged"
            reviewed=b"\x7fELF-reviewed-build";binary.write_bytes(reviewed)
            receipt={"format":"xssi-web-build-receipt-v1","binary_sha256":module.hashlib.sha256(reviewed).hexdigest(),
                     "identity":{"source_revision":"a"*40,"product":module.PRODUCT,"target":module.TARGET}}
            path=Path(str(binary)+".xssi-web-build.json");path.write_text(json.dumps(receipt))
            module.stage_verified_server(binary,staged,"a"*40)
            self.assertEqual(staged.read_bytes(),reviewed)
            with self.assertRaises(FileExistsError):
                module.stage_verified_server(binary,staged,"a"*40)
            self.assertEqual(staged.read_bytes(),reviewed)
            staged.unlink();binary.write_bytes(b"\x7fELF-replaced-build")
            with self.assertRaisesRegex(ValueError,"staged server"):
                module.stage_verified_server(binary,staged,"a"*40)
            self.assertFalse(staged.exists())
            binary.write_bytes(reviewed);receipt["identity"]["target"]="foreign-platform"
            path.write_text(json.dumps(receipt))
            with self.assertRaisesRegex(ValueError,"receipt"):
                module.stage_verified_server(binary,staged,"a"*40)
            self.assertFalse(staged.exists())
            receipt["identity"]["target"]=module.TARGET
            binary.write_bytes(reviewed);receipt["identity"]["product"]="foreign-server"
            path.write_text(json.dumps(receipt))
            with self.assertRaisesRegex(ValueError,"receipt"):
                module.stage_verified_server(binary,staged,"a"*40)
            self.assertFalse(staged.exists())

    def test_installer_is_product_source_without_a_runtime_reimplementation(self):
        root=SCRIPT.parents[1]
        self.assertTrue((root/"tools/installer/install.sh").is_file())
        self.assertFalse((root/"install.sh").exists())
        self.assertFalse((root/"crates/server/src/release_bundle.rs").exists())
        text=SCRIPT.read_text()
        self.assertIn("scripts/build-package.sh",text)
        self.assertNotIn('"verify-release"',text)
        self.assertNotIn('"release-identity"',text)

if __name__=="__main__":unittest.main()
