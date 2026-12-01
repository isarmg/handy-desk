"""Product source binding prevents remote dependencies and coedited inputs."""
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0,str(Path(__file__).resolve().parents[1]/'scripts'))
import frontend_receipt
import product_sources
import release_sbom


def sha(value):
    return hashlib.sha256(value).hexdigest()


class ProductSourceTests(unittest.TestCase):
    def setUp(self):
        temporary=tempfile.TemporaryDirectory(prefix='server-local-source-')
        self.addCleanup(temporary.cleanup)
        self.source=Path(temporary.name)/'source'
        self.web=self.source/'web'
        self.owner='xcss-web/vendor/xcss-web'
        self.directory=self.web/self.owner
        self.directory.mkdir(parents=True)
        self.files={'Cargo.toml':b'[package]\nname="xcss-web"\nversion="1.0.0"\nlicense="Apache-2.0"\n',
                    'LICENSE':b'Original Apache-2.0 fixture grant.\n',
                    'startup.js':b'export const ready=true;\n'}
        self.record={'format':1,'package':'xcss-web','version':'1.0.0',
            'origin':'https://github.com/isarmg/xcss','base_revision':'a'*40,
            'source_directory':'web/xcss-web','files':{name:sha(value) for name,value in self.files.items()}}
        for name,value in self.files.items():(self.directory/name).write_bytes(value)
        (self.directory/'SOURCE.json').write_text(json.dumps(self.record))
        subprocess.run(['git','init','--quiet',str(self.source)],check=True)
        subprocess.run(['git','-C',str(self.source),'add','.'],check=True)
        subprocess.run(['git','-C',str(self.source),'-c','user.name=Owned fixture','-c',
                        'user.email=fixture@example.invalid','commit','--quiet','-m','Record source fixture'],check=True)
        self.revision=subprocess.check_output(['git','-C',str(self.source),'rev-parse','HEAD'],text=True).strip()

    def test_runtime_uses_product_source_without_fetching_upstream(self):
        stage=self.source.parent/'stage'
        (stage/'bin').mkdir(parents=True)
        payload=b'opaque compiled Server fixture'
        (stage/'bin/handy-desk-server').write_bytes(payload)
        modules={'modules':[{'path':self.owner+'/startup.js','sha256':sha(self.files['startup.js']),
                            'files':['app.js'],'imports':[]}]}
        def target(names):
            return [{'path':'bin/handy-desk-server','sha256':sha(payload),'archive_entry':None}]
        with mock.patch.object(frontend_receipt,'download',side_effect=AssertionError('unexpected network dependency')):
            components,_=frontend_receipt.rendered_components(self.source,self.web,stage,modules,{'app.js':'1'*64},target)
        component=components[0]
        imported=(self.directory/'SOURCE.json').read_bytes()
        self.assertEqual(component['source'],{'url':'https://raw.githubusercontent.com/isarmg/handy-desk-server/'+self.revision+
            '/web/'+self.owner+'/SOURCE.json','sha256':sha(imported)})
        self.assertEqual((stage/component['licenses'][0]['path']).read_bytes(),self.files['LICENSE'])
        self.assertEqual((stage/'share/build-inputs/frontend/imports/xcss-web-SOURCE.json').read_bytes(),imported)
        self.assertIn({'path':'web/'+self.owner+'/SOURCE.json','sha256':sha(imported)},component['embedding']['source_files'])

    def test_coedited_source_and_inventory_cannot_impersonate_the_product_commit(self):
        changed=b'export const injected=true;\n'
        (self.directory/'startup.js').write_bytes(changed)
        self.record['files']['startup.js']=sha(changed)
        (self.directory/'SOURCE.json').write_text(json.dumps(self.record))
        with self.assertRaisesRegex(ValueError,'original product source revision'):
            frontend_receipt.Packages(self.web,self.source).vendor(self.owner)

    def test_runtime_inputs_require_a_tracked_product_source(self):
        (self.source/'untracked.js').write_bytes(b'untracked fixture')
        with self.assertRaisesRegex(ValueError,'declared Git commit'):
            product_sources.committed_file(self.source,self.revision,'untracked.js')
        with self.assertRaises(ValueError):
            product_sources.identity(self.directory)
    def test_committed_server_subtree_uses_outer_commit_and_exact_files(self):
        server = self.source / 'server'
        server.mkdir()
        (server / 'module.js').write_bytes(b'export const ready=true;\n')
        with self.assertRaises(ValueError):
            product_sources.identity(server)
        product_sources.git(self.source, 'add', 'server')
        product_sources.git(self.source, '-c', 'user.name=Owned fixture', '-c',
            'user.email=fixture@example.invalid', 'commit', '--quiet', '-m', 'Record server subtree')
        product, revision = product_sources.identity(server)
        self.assertEqual(product, server)
        self.assertEqual(product_sources.committed_file(server, revision, 'module.js'), b'export const ready=true;\n')
        self.assertEqual(product_sources.source_url(server, revision, 'module.js'),
            f'https://raw.githubusercontent.com/isarmg/handy-desk/{revision}/server/module.js')
        (server / 'module.js').write_bytes(b'export const changed=true;\n')
        with self.assertRaisesRegex(ValueError, 'original product source revision'):
            product_sources.committed_file(server, revision, 'module.js')

    def test_installed_lifecycle_requires_the_same_owned_clean_product_commit(self):
        template=Path(__file__).with_name('installed_lifecycle.py')
        harness=self.source/'tools/installer/tests/installed_lifecycle.py'
        harness.parent.mkdir(parents=True)
        harness.write_bytes(template.read_bytes())
        adapter=self.source/'scripts/adapter.py'
        adapter.parent.mkdir()
        marker=self.source.parent/'adapter-executed'
        adapter.write_text("PRODUCT='handy-desk-server'\nACCOUNT='isarmg-handy-desk-server'\nSERVICES=('handy-desk-server.service',)\n"+
            "from pathlib import Path\nPath("+repr(str(marker))+").touch()\n")
        subprocess.run(['git','-C',str(self.source),'add','.'],check=True)
        subprocess.run(['git','-C',str(self.source),'-c','user.name=Owned fixture','-c',
            'user.email=fixture@example.invalid','commit','--quiet','-m','Record lifecycle fixtures'],check=True)
        revision=subprocess.check_output(['git','-C',str(self.source),'rev-parse','HEAD'],text=True).strip()
        # The real lifecycle job uses sudo on a runner-owned product checkout.
        if os.geteuid()==0:
            owner=self.source.stat()
            os.chown(self.source,65534,65534)
            self.addCleanup(os.chown,self.source,owner.st_uid,owner.st_gid)
        def load(file):
            spec=importlib.util.spec_from_file_location('owned_lifecycle_fixture',file)
            module=importlib.util.module_from_spec(spec)
            spec.loader.exec_module(module)
            return module
        current=load(harness)
        self.assertEqual(current.load_adapter(adapter,revision).PRODUCT,'handy-desk-server')
        self.assertTrue(marker.exists())
        marker.unlink()
        adapter.write_text(adapter.read_text()+'# uncommitted source\n')
        with self.assertRaisesRegex(RuntimeError,'exact clean candidate'):
            current.load_adapter(adapter,revision)
        self.assertFalse(marker.exists())
        subprocess.run(['git','-c','safe.directory='+str(self.source),'-C',str(self.source),'checkout','--','scripts/adapter.py'],check=True)
        foreign=self.source.parent/'foreign-installer/tests/installed_lifecycle.py'
        foreign.parent.mkdir(parents=True)
        foreign.write_bytes(harness.read_bytes())
        with self.assertRaisesRegex(RuntimeError,'candidate product repository'):
            load(foreign).load_adapter(adapter,revision)
        self.assertFalse(marker.exists())


class EmbeddedFrontendReceiptTests(unittest.TestCase):
    def test_embedded_maple_regular_binds_the_committed_font_and_license(self):
        fonts = Path(__file__).resolve().parents[3] / 'web/public/fonts'
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            repository = root / 'source'
            source, stage = repository / 'server', root / 'stage'
            web = source / 'web'
            public, dist = web / 'public/fonts', web / 'dist'
            public.mkdir(parents=True)
            (dist / 'fonts').mkdir(parents=True)
            (stage / 'share').mkdir(parents=True)
            (stage / 'bin').mkdir()
            binary = 'bin/handy-desk-server'
            (stage / binary).write_bytes(b'compiled server fixture')
            (source / 'xcss-web-build.json').write_text(json.dumps({'web': {'directory': 'web'}}))
            receipt = stage / 'share/external-components.json'
            receipt.write_text(json.dumps({'format_version': 1, 'runtime_roots': [], 'components': []}))
            metadata = root / 'frontend.json'
            (web / 'app.js').write_bytes(b'export const ready = true;')
            (dist / 'app.js').write_bytes((web / 'app.js').read_bytes())

            def record_outputs():
                outputs = [
                    {'path': path.relative_to(dist).as_posix(), 'sha256': sha(path.read_bytes())}
                    for path in sorted(dist.rglob('*')) if path.is_file()
                ]
                metadata.write_text(json.dumps({
                    'format_version': 1, 'distribution': 'dist', 'outputs': outputs,
                    'modules': [{'path': 'app.js', 'sha256': sha((web / 'app.js').read_bytes()),
                                 'files': ['app.js'], 'imports': []}],
                }))
                (stage / 'share/web-assets.json').write_text(json.dumps({
                    'format': 'web-assets-v1', 'files': outputs,
                }))

            record_outputs()
            self.assertEqual(frontend_receipt.generate(source, stage, metadata, binary), [])

            names = (frontend_receipt.MAPLE_FONT, 'OFL.txt', 'provenance.json')
            for name in names:
                contents = (fonts / name).read_bytes()
                (public / name).write_bytes(contents)
                (dist / 'fonts' / name).write_bytes(contents)
            product_sources.git(repository, 'init', '--quiet')
            product_sources.git(repository, 'add', 'server/web/public', 'server/web/app.js')
            product_sources.git(repository, '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                                'commit', '--quiet', '-m', 'Record font source inputs')

            record_outputs()
            component, = frontend_receipt.generate(source, stage, metadata, binary)
            self.assertEqual(component['name'], 'Maple Mono Regular')
            _, revision = product_sources.identity(source)
            self.assertEqual(component['source']['url'],
                             f'https://raw.githubusercontent.com/isarmg/handy-desk/{revision}/server/web/public/fonts/provenance.json')
            self.assertEqual(component['files'], [{'path': binary, 'sha256': sha((stage / binary).read_bytes()),
                                                   'archive_entry': None}])
            self.assertEqual({item['path'] for item in component['embedding']['source_files']},
                             {f'web/public/fonts/{name}' for name in names})
            self.assertEqual((stage / component['licenses'][0]['path']).read_bytes(), (public / 'OFL.txt').read_bytes())
            self.assertEqual(json.loads(receipt.read_text())['components'], [component])
            sbom = release_sbom.finalize(stage, [], receipt, 'handy-desk-server', '4.0.0',
                                         revision, 'x86_64-unknown-linux-gnu', build_input_root=source)
            self.assertIn(component['ref'], {item['bom-ref'] for item in json.loads(sbom.read_text())['components']})

            (dist / 'fonts' / frontend_receipt.MAPLE_FONT).write_bytes(b'replaced font')
            record_outputs()
            with self.assertRaisesRegex(ValueError, 'differs from the reviewed font source'):
                frontend_receipt.generate(source, stage, metadata, binary)

            for name in names:
                (dist / 'fonts' / name).unlink()
            record_outputs()
            with self.assertRaisesRegex(ValueError, 'omits the reviewed Maple Regular asset'):
                frontend_receipt.generate(source, stage, metadata, binary)

    def test_rejects_obsolete_web_receipts_and_untracked_runtime_assets(self):
        for asset, extra, error in (
            ('app.js', {'rust': {}}, 'Rust runtime receipt has no actual WASM output'),
            ('app.wasm', {}, 'compiled WASM has no actual Rust runtime graph receipt'),
            ('inter.woff2', {}, 'outside the reviewed Maple Regular asset'),
            ('fonts/MapleMonoFull-Regular.woff2', {}, 'outside the reviewed Maple Regular asset'),
            ('fonts/MapleMonoFull-Bold.woff2', {}, 'outside the reviewed Maple Regular asset'),
        ):
            with self.subTest(asset=asset, extra=extra), tempfile.TemporaryDirectory() as temporary:
                source = Path(temporary) / 'source'
                dist = source / 'web/dist'
                stage = Path(temporary) / 'stage'
                dist.mkdir(parents=True)
                (stage / 'share').mkdir(parents=True)
                (stage / 'bin').mkdir()
                (stage / 'bin/handy-desk-server').write_bytes(b'compiled server fixture')
                (source / 'xcss-web-build.json').write_text(json.dumps({'web': {'directory': 'web'}}))
                payload = b'asset fixture'
                (dist / asset).parent.mkdir(parents=True, exist_ok=True)
                (dist / asset).write_bytes(payload)
                record = {'path': asset, 'sha256': sha(payload)}
                metadata = Path(temporary) / 'frontend.json'
                metadata.write_text(json.dumps({
                    'format_version': 1, 'distribution': 'dist', 'modules': [],
                    'outputs': [record], **extra,
                }))
                (stage / 'share/web-assets.json').write_text(json.dumps({
                    'format': 'web-assets-v1', 'files': [{**record, 'size': len(payload)}],
                }))
                with self.assertRaisesRegex(ValueError, error):
                    frontend_receipt.generate(source, stage, metadata, 'bin/handy-desk-server')


class RuntimeSourceCacheTests(unittest.TestCase):
    def setUp(self):
        temporary=tempfile.TemporaryDirectory(prefix='server-runtime-cache-')
        self.addCleanup(temporary.cleanup)
        self.cache=Path(temporary.name)
        self.payload=b'original pinned distribution fixture'
        self.expected=sha(self.payload)
        self.url='https://example.invalid/original.zip'

    def test_exact_cache_hit_is_verified_without_network_or_writes(self):
        archive=self.cache/self.expected
        archive.write_bytes(self.payload)
        before=archive.stat()
        with mock.patch.dict(os.environ,{'XSSI_RUNTIME_SOURCE_CACHE':str(self.cache)}), \
                mock.patch.object(frontend_receipt.urllib.request,'build_opener',side_effect=AssertionError('unexpected network')):
            self.assertEqual(frontend_receipt.download(self.url,self.expected),self.payload)
            with self.assertRaisesRegex(ValueError,'public HTTPS'):
                frontend_receipt.download('http://example.invalid/original.zip',self.expected)
        self.assertEqual(list(self.cache.iterdir()),[archive])
        self.assertEqual(archive.stat().st_mtime_ns,before.st_mtime_ns)

    def test_corrupt_unsafe_or_oversized_cache_is_rejected_without_fallback(self):
        archive=self.cache/self.expected
        target=self.cache/'original'
        with mock.patch.dict(os.environ,{'XSSI_RUNTIME_SOURCE_CACHE':str(self.cache)}), \
                mock.patch.object(frontend_receipt.urllib.request,'build_opener',side_effect=AssertionError('unexpected network')):
            archive.write_bytes(b'corrupt fixture')
            with self.assertRaisesRegex(ValueError,'cache archive SHA-256 differs'):
                frontend_receipt.download(self.url,self.expected)
            archive.unlink()
            target.write_bytes(self.payload)
            archive.symlink_to(target)
            with self.assertRaisesRegex(ValueError,'link'):
                frontend_receipt.download(self.url,self.expected)
            archive.unlink()
            os.link(target,archive)
            with self.assertRaisesRegex(ValueError,'single-link'):
                frontend_receipt.download(self.url,self.expected)
            archive.unlink()
            archive.write_bytes(self.payload)
            with mock.patch.object(frontend_receipt,'MAX_ARCHIVE',len(self.payload)-1):
                with self.assertRaisesRegex(ValueError,'bounded'):
                    frontend_receipt.download(self.url,self.expected)
            with mock.patch.dict(os.environ,{'XSSI_RUNTIME_SOURCE_CACHE':'relative-cache'}):
                with self.assertRaisesRegex(ValueError,'absolute physical directory'):
                    frontend_receipt.download(self.url,self.expected)
            directory_link=self.cache/'directory-link'
            directory_link.symlink_to(self.cache,target_is_directory=True)
            with mock.patch.dict(os.environ,{'XSSI_RUNTIME_SOURCE_CACHE':str(directory_link)}):
                with self.assertRaisesRegex(ValueError,'physical directories'):
                    frontend_receipt.download(self.url,self.expected)
            with self.assertRaisesRegex(ValueError,'SHA-256 is invalid'):
                frontend_receipt.download(self.url,'../not-a-sha')

    def test_missing_cache_unset_cache_and_unpinned_sources_use_original_downloader(self):
        for mode in ('missing','unset','unpinned'):
            with self.subTest(mode=mode), mock.patch.dict(os.environ,clear=False):
                os.environ.pop('XSSI_RUNTIME_SOURCE_CACHE',None)
                if mode!='unset':
                    os.environ['XSSI_RUNTIME_SOURCE_CACHE']=str(self.cache) if mode=='missing' else 'unused-relative-cache'
                response=io.BytesIO(self.payload)
                response.geturl=lambda:self.url
                with mock.patch.object(frontend_receipt.urllib.request,'build_opener') as factory:
                    factory.return_value.open.return_value=response
                    expected=None if mode=='unpinned' else self.expected
                    self.assertEqual(frontend_receipt.download(self.url,expected),self.payload)
                    factory.return_value.open.assert_called_once_with(self.url,timeout=60)
                    self.assertIsInstance(factory.call_args.args[0],frontend_receipt.HTTPSRedirects)


if __name__=='__main__':
    unittest.main()
