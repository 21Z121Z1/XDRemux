"""Portable lifecycle models; no Apple service/import acceptance is claimed."""
from contextlib import redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from scripts.apple.pvt_native_import import check_native_import as product
from scripts.apple.pvt_native_import import readiness_control as control


class ControlModel:
    source_sha = 'a' * 40
    uuid = '11111111-2222-3333-4444-555555555555'
    foreign = 'AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE'
    runtime = 'com.apple.CoreSimulator.SimRuntime.iOS-27-0'
    device = 'com.apple.CoreSimulator.SimDeviceType.iPhone-11'

    def __init__(self, root, failure=None, payload=None):
        self.root, self.failure, self.payload = root, failure, payload
        self.devices = root / 'devices'; self.devices.mkdir()
        (self.devices / self.foreign).mkdir()
        self.commands, self.probes = [], 0
        self.report = {'commands': [], 'expected_head': self.source_sha,
                       'control_stdout_path': str(root / 'control-listapps.stdout')}

    def run(self, name, argv, *, timeout=60, required=True):
        argv = list(map(str, argv)); self.commands.append((name, argv, timeout))
        result = subprocess.CompletedProcess(argv, 0, b'', b'')
        if name == 'control-runtimes':
            value = {'runtimes': [{'identifier': self.runtime, 'version': '27.0', 'isAvailable': True,
                                  'supportedDeviceTypes': [{'identifier': self.device}]}]}
        elif name == 'control-device-types':
            value = {'devicetypes': [{'identifier': self.device, 'productFamily': 'iPhone',
                                     'minRuntimeVersion': 13 * 65536}]}
        elif name == 'control-create':
            if self.failure == 'create-timeout': raise control.ReadinessBlocked('create client result unknown')
            (self.devices / self.uuid).mkdir(); result.stdout = (self.uuid + '\n').encode(); return result
        elif name in ('control-boot', 'control-bootstatus', 'control-shutdown', 'control-delete'):
            self.assert_owned(argv)
            if self.failure == name:
                raise control.ReadinessBlocked(name + ' result unknown')
            if name == 'control-bootstatus':
                result.stdout = (f'Monitoring boot status for owned ({self.uuid}).\n'
                                 '[2026-10-23 08:00:00 +0000] Status=4294967295, isTerminal=YES, Elapsed=00:54.\n'
                                 '\tFinished\n').encode()
            if name == 'control-delete': (self.devices / self.uuid).rmdir()
            return result
        elif name == 'control-listapps':
            self.assert_owned(argv)
            if self.failure == 'inventory-timeout': raise control.ReadinessBlocked('inventory timeout')
            if self.failure == 'inventory-error': result.returncode = 1; return result
            result.stdout = self.payload if self.payload is not None else b'{"com.apple.mobileslideshow": {}}'
            Path(self.report['control_stdout_path']).write_bytes(result.stdout)
            return result
        elif name == 'control-inventory-plist':
            assert Path(argv[-1]).read_bytes() == self.payload
            result.stdout = b'{"openstep": {}}'; return result
        elif name == 'control-cleanup-verification':
            if self.failure == 'cleanup-query': raise control.ReadinessBlocked('verification timeout')
            rows = [{'udid': self.foreign}]
            if self.failure == 'cleanup-present': rows.append({'udid': self.uuid})
            value = {'devices': {self.runtime: rows}}
        else:
            raise AssertionError('unexpected native action: ' + name)
        result.stdout = json.dumps(value).encode(); return result

    def assert_owned(self, argv):
        assert self.uuid in argv and self.foreign not in argv

    def probe(self, runtime=None, device=None):
        assert (runtime, device) == (self.runtime, self.device)
        self.probes += 1
        self.assert_control_cleaned()
        assert self.report['status'] == 'product-probe-running'
        return 0, {'head': self.source_sha, 'selected_runtime': self.runtime,
                   'selected_device_type': self.device,
                   'status': 'native-direct-pvt-import-and-readback-pass', 'cleanup_status': 'completed',
                   'synthetic_input_unchanged': True, 'package_bytes_unchanged': True}

    def assert_control_cleaned(self):
        assert not (self.devices / self.uuid).exists() and (self.devices / self.foreign).exists()

    def execute(self, probe=None, *, capture_diagnostics=None):
        return control.run_control_and_probe(self.run, product.select_device, probe or self.probe,
                                             self.report, 'pvt-readiness-control-' + 'a' * 32, self.devices,
                                             expected_head=self.source_sha, capture_diagnostics=capture_diagnostics)


class ReadinessControlTests(unittest.TestCase):
    def test_zero_exit_migration_failure_never_queries_inventory_or_product(self):
        stdout = (Path(__file__).parent / 'fixtures/pvt_boot_status/data-migration-failed.stdout').read_bytes()
        with tempfile.TemporaryDirectory() as raw:
            model = ControlModel(Path(raw))
            model.uuid = '481E73B6-B8CB-49EC-9C8F-42C86B91A2E2'
            original = model.run
            def run(name, argv, **kwargs):
                result = original(name, argv, **kwargs)
                if name == 'control-bootstatus': result.stdout = stdout
                return result
            model.run = run
            model.execute()
            self.assertEqual(model.probes, 0)
            self.assertEqual(model.report['control']['listapps_attempts'], 0)
            self.assertEqual(model.report['status'], 'control-environment-blocked')
            self.assertIn('Data Migration Failed', model.report['control']['reason'])
            model.assert_control_cleaned()

    def test_main_pinned_pair_cannot_follow_new_runtime_or_fall_back_when_absent(self):
        repo = Path(control.__file__).resolve().parents[3]
        original_control = control.run_control_and_probe
        for absent in (False, True):
            with self.subTest(absent=absent), tempfile.TemporaryDirectory() as raw:
                root = Path(raw)
                model = ControlModel(root)
                original_run = model.run
                def run(name, argv, **kwargs):
                    result = original_run(name, argv, **kwargs)
                    if name == 'control-runtimes':
                        data = json.loads(result.stdout)
                        newer = {**data['runtimes'][0], 'identifier': model.runtime + '-new', 'version': '27.1'}
                        data['runtimes'] = ([] if absent else data['runtimes']) + [newer]
                        result.stdout = json.dumps(data).encode()
                    return result
                def environment(run_ignored, choose, invoke, report, name, device_root, **kwargs):
                    model.report = report
                    original_control(run, choose, model.probe, report, name, model.devices,
                                     expected_head=model.source_sha)
                argv = ['control', '--repo', str(repo), '--expected-head', model.source_sha,
                        '--output-root', str(root / 'control'), '--product-output-root', str(root / 'product'),
                        '--required-runtime', model.runtime, '--required-device-type', model.device,
                        '--execute-owned-simulator']
                with patch.object(sys, 'argv', argv), patch.object(control, 'checkout_facts', return_value={}), \
                        patch.object(control, 'source_bindings', return_value={}), \
                        patch.object(control.platform, 'system', return_value='Darwin'), \
                        patch.object(control.platform, 'machine', return_value='arm64'), \
                        patch.object(control, 'run_control_and_probe', side_effect=environment), \
                        redirect_stdout(io.StringIO()):
                    self.assertEqual(control.main(), 2 if absent else 0)
                self.assertEqual(model.probes, 0 if absent else 1)
                if absent:
                    self.assertEqual([name for name, _, _ in model.commands],
                                     ['control-runtimes', 'control-device-types'])
                    self.assertEqual(model.report['control']['cleanup_status'], 'not-created')
                else:
                    self.assertEqual(model.report['control']['selected_runtime'], model.runtime)
                    self.assertEqual(model.report['control']['selected_device_type'], model.device)

    def test_partial_control_pin_is_rejected_before_output_or_source_reads(self):
        for flag in ('--required-runtime', '--required-device-type'):
            with self.subTest(flag=flag), tempfile.TemporaryDirectory() as raw:
                root = Path(raw)
                argv = ['control', '--repo', str(root), '--expected-head', 'a' * 40,
                        '--output-root', str(root / 'control'), '--product-output-root', str(root / 'product'),
                        flag, 'value']
                with patch.object(sys, 'argv', argv), patch.object(control, 'checkout_facts') as checkout, \
                        redirect_stdout(io.StringIO()), patch.object(sys, 'stderr', io.StringIO()):
                    with self.assertRaises(SystemExit) as error: control.main()
                self.assertEqual(error.exception.code, 2)
                checkout.assert_not_called()
                self.assertFalse((root / 'control').exists())

    def test_boot_monitor_starts_the_owned_device_before_inventory(self):
        with tempfile.TemporaryDirectory() as raw:
            model = ControlModel(Path(raw))
            model.execute()
            boot_commands = [(argv, timeout) for _, argv, timeout in model.commands
                             if argv[2] in ('boot', 'bootstatus')]
            self.assertEqual(boot_commands, [
                (['xcrun', 'simctl', 'bootstatus', model.uuid, '-b'], 180)])
            names = [name for name, _, _ in model.commands]
            self.assertLess(names.index('control-bootstatus'), names.index('control-listapps'))

    def test_boot_monitor_failure_cleans_up_without_inventory_or_product(self):
        with tempfile.TemporaryDirectory() as raw:
            model = ControlModel(Path(raw), 'control-bootstatus')
            model.execute()
            self.assertEqual(model.probes, 0)
            self.assertEqual(model.report['control']['listapps_attempts'], 0)
            self.assertEqual(model.report['status'], 'control-environment-blocked')
            self.assertFalse(any(argv[2] in ('boot', 'listapps') for _, argv, _ in model.commands))
            model.assert_control_cleaned()

    def test_main_persists_failed_control_diagnostics_without_running_product(self):
        repo = Path(control.__file__).resolve().parents[3]
        with tempfile.TemporaryDirectory() as raw:
            root = Path(raw)
            m = ControlModel(root, 'inventory-timeout')
            host_commands = []
            original_run = subprocess.run
            boot_observer = os.environ.get('XDREMUX_PVT_BOOT_STATUS')
            def owned_process(argv, cwd, stdout_path, stderr_path, **kwargs):
                stdout_path.write_bytes(b''); stderr_path.write_bytes(b'')
                if stdout_path.stem == 'host-simulator-log':
                    self.assertTrue((m.devices / m.uuid).exists())
                    self.assertIn(m.uuid, argv[-1])
                    host_commands.append(argv)
                    return {'exit_code': 0}
                result = m.run(stdout_path.stem, argv, timeout=kwargs['timeout'])
                stdout_path.write_bytes(result.stdout)
                return {'exit_code': result.returncode}
            def host_command(argv, **kwargs):
                if boot_observer and argv == [boot_observer, m.uuid]:
                    return original_run(argv, **kwargs)
                self.assertEqual(argv, ['/usr/bin/vm_stat'])
                return subprocess.CompletedProcess(argv, 0, b'', b'')
            original_exec = control.importlib.util.module_from_spec
            def probe_module(spec):
                module = original_exec(spec)
                original_loader = spec.loader.exec_module
                def load(target):
                    original_loader(target)
                    target.run_owned_process = owned_process
                spec.loader.exec_module = load
                return module
            argv = ['readiness_control.py', '--repo', str(repo), '--expected-head', m.source_sha,
                    '--output-root', str(root / 'control'), '--product-output-root', str(root / 'product'),
                    '--execute-owned-simulator']
            with patch.object(sys, 'argv', argv), patch.object(control, 'checkout_facts', return_value={}), \
                    patch.object(control, 'source_bindings', return_value={}), \
                    patch.object(control.platform, 'system', return_value='Darwin'), \
                    patch.object(control.platform, 'machine', return_value='arm64'), \
                    patch.object(Path, 'home', return_value=root), \
                    patch.object(control.importlib.util, 'module_from_spec', side_effect=probe_module), \
                    patch.object(control.subprocess, 'run', side_effect=host_command), redirect_stdout(io.StringIO()):
                self.assertEqual(control.main(), 2)
            report = json.loads(next((root / 'control').glob('control-*/result.json')).read_text())
            self.assertEqual(report['reason'], 'inventory timeout')
            self.assertEqual(report['product_probe_invocations'], 0)
            self.assertEqual(report['control']['host_simulator_diagnostics']['owned_udid'], m.uuid)
            self.assertEqual(len(host_commands), 1)
            m.assert_control_cleaned()

    def test_failed_control_captures_owned_diagnostics_before_cleanup(self):
        for error in (None, control.ReadinessBlocked('diagnostic timeout'), ValueError('bad diagnostic'),
                      product.Blocked('host query failed')):
            with self.subTest(error=error), tempfile.TemporaryDirectory() as raw:
                m = ControlModel(Path(raw), 'inventory-timeout')
                calls = []
                def capture(run, owned, facts, *, include_host_processes):
                    self.assertFalse(include_host_processes)
                    self.assertEqual(owned, m.uuid)
                    self.assertEqual(facts['source_head'], m.source_sha)
                    self.assertEqual(facts['name'], 'pvt-readiness-control-' + 'a' * 32)
                    self.assertTrue((m.devices / owned).is_dir())
                    self.assertFalse(any(c[0] == 'control-shutdown' for c in m.commands))
                    calls.append(owned)
                    if error: raise error
                    facts['host_simulator_diagnostics'] = {'owned_udid': owned}
                control.run_control_and_probe(m.run, product.select_device, m.probe, m.report,
                    'pvt-readiness-control-' + 'a' * 32, m.devices, expected_head=m.source_sha,
                    capture_diagnostics=capture)
                self.assertEqual(calls, [m.uuid])
                self.assertEqual(m.report['control']['reason'], 'inventory timeout')
                self.assertEqual(m.report['control']['cleanup_status'], 'verified-absent')
                self.assertEqual(m.report['product_probe_invocations'], 0)
                self.assertEqual(m.probes, 0)
                self.assertEqual([c[2] for c in m.commands if c[0] == 'control-listapps'], [120])
                self.assertEqual('host_diagnostic_error' in m.report['control'], error is not None)
                m.assert_control_cleaned()

    def test_control_without_owned_uuid_or_with_passed_inventory_skips_diagnostics(self):
        for failure in ('create-timeout', None, 'control-shutdown'):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory() as raw:
                m = ControlModel(Path(raw), failure)
                with patch.object(product, 'capture_host_simulator_diagnostics') as capture:
                    control.run_control_and_probe(m.run, product.select_device, m.probe, m.report,
                        'pvt-readiness-control-' + 'a' * 32, m.devices, expected_head=m.source_sha,
                        capture_diagnostics=capture)
                capture.assert_not_called()

    def test_control_diagnostic_mode_never_queries_host_processes(self):
        with tempfile.TemporaryDirectory() as raw:
            home = Path(raw)
            owned = ControlModel.uuid
            device = home / 'Library/Developer/CoreSimulator/Devices' / owned
            device.mkdir(parents=True)
            (device / 'device.plist').write_bytes(plistlib.dumps({'UDID': owned, 'state': 3}))
            log = home / 'Library/Logs/CoreSimulator' / owned / 'system.log'
            log.parent.mkdir(parents=True); log.write_text('owned simulator log')
            facts = {'owned_udid': owned, 'source_head': ControlModel.source_sha,
                     'name': 'pvt-readiness-control-' + 'a' * 32}
            commands = []
            def host_command(argv, **kwargs):
                self.assertEqual(argv, ['/usr/bin/vm_stat'])
                return subprocess.CompletedProcess(argv, 0, b'Pages free: 4.\n', b'')
            def run(name, argv, **kwargs):
                commands.append(argv)
                self.assertEqual(kwargs['timeout'], 5)
                self.assertIn(owned, argv[-1])
                return subprocess.CompletedProcess(argv, 0, b'', b'')
            with patch.object(Path, 'home', return_value=home), \
                    patch.object(product.subprocess, 'run', side_effect=host_command):
                result = product.capture_host_simulator_diagnostics(run, owned, facts, include_host_processes=False)
            self.assertEqual(result['device']['UDID'], owned)
            self.assertEqual(result['source_head'], facts['source_head'])
            self.assertEqual(result['session_id'], facts['name'])
            self.assertEqual(result['system_log']['text'], 'owned simulator log')
            self.assertEqual(result['processes'], [])
            self.assertEqual(len(commands), 1)

    def test_checkout_binding_refuses_a_different_head_or_dirty_source(self):
        for replies in (['b' * 40, 'c' * 40, ''], ['a' * 40, 'c' * 40, ' M file']):
            with self.subTest(replies=replies), patch.object(control.subprocess, 'check_output', side_effect=replies):
                with self.assertRaises(control.ReadinessBlocked):
                    control.checkout_facts(Path('/source'), 'a' * 40)

    def test_checkout_binding_requires_full_sha_and_observes_the_actual_tree(self):
        with patch.object(control.subprocess, 'check_output') as git:
            with self.assertRaises(control.ReadinessBlocked): control.checkout_facts(Path('/source'), 'main')
            git.assert_not_called()
        with patch.object(control.subprocess, 'check_output', side_effect=['a' * 40, 'c' * 40, '']):
            self.assertEqual(control.checkout_facts(Path('/source'), 'a' * 40),
                             {'head': 'a' * 40, 'tree': 'c' * 40, 'status': ''})

    def test_current_checkout_command_and_receipt_use_the_requested_complete_head(self):
        repo = Path(control.__file__).resolve().parents[3]
        original_run = subprocess.run
        original_control = control.run_control_and_probe
        for expected in ('a' * 40, 'b' * 40):
            with self.subTest(expected=expected), tempfile.TemporaryDirectory() as raw:
                root = Path(raw)
                model = ControlModel(root)
                model.source_sha = expected
                commands = []
                def subprocess_run(argv, **kwargs):
                    if argv[0] != sys.executable:
                        return original_run(argv, **kwargs)
                    commands.append(argv)
                    model.assert_control_cleaned()
                    receipt = root / 'product' / 'pvt-native-test' / 'result.json'
                    receipt.parent.mkdir()
                    _, result = model.probe(model.runtime, model.device)
                    receipt.write_text(json.dumps(result))
                    return subprocess.CompletedProcess(argv, 0)
                def environment(run, choose, invoke, report, name, device_root, *, expected_head, capture_diagnostics=None):
                    model.report = report
                    original_control(model.run, choose, invoke, report, name, model.devices,
                                     expected_head=expected_head)
                argv = ['readiness_control.py', '--repo', str(repo), '--expected-head', expected,
                        '--output-root', str(root / 'control'), '--product-output-root', str(root / 'product'),
                        '--execute-owned-simulator']
                if expected == 'b' * 40:
                    argv += ['--required-runtime', model.runtime, '--required-device-type', model.device]
                facts = {'head': expected, 'tree': 'c' * 40, 'status': ''}
                with patch.object(sys, 'argv', argv), patch.object(control, 'checkout_facts', return_value=facts) as checkout, \
                        patch.object(control.platform, 'system', return_value='Darwin'), \
                        patch.object(control.platform, 'machine', return_value='arm64'), \
                        patch.object(control, 'run_control_and_probe', side_effect=environment), \
                        patch.object(control.subprocess, 'run', side_effect=subprocess_run), redirect_stdout(io.StringIO()):
                    self.assertEqual(control.main(), 0)
                checkout.assert_called_once_with(repo, expected)
                self.assertEqual(len(commands), 1)
                command = commands[0]
                self.assertEqual(command[1], str(repo / 'scripts/apple/pvt_native_import/check_native_import.py'))
                self.assertEqual(command[command.index('--repo') + 1], str(repo))
                self.assertEqual(command[command.index('--expected-head') + 1], expected)
                self.assertEqual(command[command.index('--cli') + 1], str(repo / 'target/debug/xdremux'))
                self.assertEqual(command[command.index('--required-runtime') + 1], model.runtime)
                self.assertEqual(command[command.index('--required-device-type') + 1], model.device)
                report = json.loads(next((root / 'control').glob('control-*/result.json')).read_text())
                self.assertEqual(report['source'], facts)
                self.assertEqual(report['expected_head'], expected)
                self.assertEqual(report['product_result']['head'], expected)
                self.assertEqual(set(report['source_bindings']['product_trees']),
                                 {'Cargo.toml', 'Cargo.lock', 'Package.swift', 'crates', 'Sources', 'fixtures'})
                for path, digest in report['source_bindings']['product_trees'].items():
                    self.assertEqual(digest, subprocess.check_output(
                        ['git', '-C', str(repo), 'rev-parse', 'HEAD:' + path],
                        text=True, timeout=10).strip())
                self.assertEqual(report['product_probe_sha256'], hashlib.sha256(Path(command[1]).read_bytes()).hexdigest())
                self.assertEqual(report['source_bindings']['probe_files_sha256']['scripts/apple/pvt_native_import/readiness_control.py'],
                                 hashlib.sha256(Path(control.__file__).read_bytes()).hexdigest())
                self.assertEqual(report['product_probe_invocations'], 1)

    def test_readiness_independently_rejects_an_unsupported_selected_pair_before_creation(self):
        with tempfile.TemporaryDirectory() as raw:
            model = ControlModel(Path(raw))
            control.run_control_and_probe(model.run, lambda *_: (model.runtime, 'unsupported-phone'),
                                          model.probe, model.report, 'pvt-readiness-control-' + 'a' * 32,
                                          model.devices, expected_head=model.source_sha)
            self.assertEqual(model.report['status'], 'control-environment-blocked')
            self.assertEqual(model.probes, 0)
            self.assertEqual([name for name, _, _ in model.commands], ['control-runtimes', 'control-device-types'])
            self.assertEqual(model.report['control']['cleanup_status'], 'not-created')

    def test_absent_runtime_support_blocks_before_simulator_creation(self):
        with tempfile.TemporaryDirectory() as raw:
            model = ControlModel(Path(raw))
            original_run = model.run
            def run(name, argv, **kwargs):
                result = original_run(name, argv, **kwargs)
                if name == 'control-runtimes':
                    value = json.loads(result.stdout)
                    del value['runtimes'][0]['supportedDeviceTypes']
                    result.stdout = json.dumps(value).encode()
                return result
            model.run = run
            model.execute()
            self.assertEqual(model.report['status'], 'control-environment-blocked')
            self.assertEqual(model.probes, 0)
            self.assertEqual([name for name, _, _ in model.commands], ['control-runtimes', 'control-device-types'])
            self.assertEqual(model.report['control']['cleanup_status'], 'not-created')

    def test_success_is_one_parsed_query_then_verified_cleanup_then_one_current_probe(self):
        for payload in (None, plistlib.dumps({'com.apple.mobileslideshow': {}}), b'{ openstep = {}; }'):
            with self.subTest(payload=payload), tempfile.TemporaryDirectory() as raw:
                m = ControlModel(Path(raw), payload=payload); m.execute()
                self.assertEqual(m.report['status'], 'native-direct-pvt-import-and-readback-pass')
                self.assertEqual(m.probes, 1)
                queries = [c for c in m.commands if c[0] == 'control-listapps']
                self.assertEqual(len(queries), 1); self.assertLessEqual(queries[0][2], 120)
                self.assertEqual(next(c[2] for c in m.commands if c[0] == 'control-bootstatus'), 180)
                self.assertTrue(m.report['control_prewarms_core_simulator'])
                self.assertEqual(m.report['control']['cleanup_status'], 'verified-absent')
                m.assert_control_cleaned()

    def test_bad_or_unresponsive_inventory_never_retries_or_runs_the_product_probe(self):
        for failure, payload in [('inventory-timeout', None), ('inventory-error', None),
                                 (None, b'[]'), (None, b'{"bundle": []}')]:
            with self.subTest(failure=failure, payload=payload), tempfile.TemporaryDirectory() as raw:
                m = ControlModel(Path(raw), failure, payload); m.execute()
                self.assertEqual(m.probes, 0)
                self.assertEqual(sum(c[0] == 'control-listapps' for c in m.commands), 1)
                self.assertEqual(m.report['status'], 'control-environment-blocked')
                m.assert_control_cleaned()

    def test_slow_inventory_can_complete_within_a_bounded_startup_budget(self):
        for reply_after, accepted in ((30, True), (121, False)):
            with self.subTest(reply_after=reply_after), tempfile.TemporaryDirectory() as raw:
                m = ControlModel(Path(raw))
                original = m.run
                def run(name, argv, **kwargs):
                    if name == 'control-listapps' and reply_after > kwargs['timeout']:
                        raise control.ReadinessBlocked('inventory did not reply within its deadline')
                    return original(name, argv, **kwargs)
                m.run = run
                m.execute()
                self.assertEqual(m.probes, int(accepted))
                self.assertEqual(m.report['control']['status'], 'passed-cleaned' if accepted else 'blocked')
                m.assert_control_cleaned()

    def test_inventory_timeout_preserves_owned_host_diagnostics_before_cleanup(self):
        with tempfile.TemporaryDirectory() as raw:
            m = ControlModel(Path(raw), 'inventory-timeout')
            m.report['commands'].append({'name': 'control-listapps', 'outcome': 'uncertain-after-timeout'})
            def diagnose(run, owned, report, *, include_host_processes):
                self.assertFalse(include_host_processes)
                self.assertEqual(owned, m.uuid)
                self.assertTrue((m.devices / owned).is_dir())
                self.assertEqual(report['owned_udid'], owned)
                report['host_simulator_diagnostics'] = {'owned_udid': owned, 'processes': [],
                    'source_head': report['source_head'], 'session_id': report['name']}
            with patch.object(product, 'capture_host_simulator_diagnostics', side_effect=diagnose) as collector:
                m.execute(capture_diagnostics=collector)
            collector.assert_called_once()
            facts = m.report['control']
            self.assertEqual(facts['host_simulator_diagnostics']['owned_udid'], m.uuid)
            self.assertEqual(facts['host_simulator_diagnostics']['source_head'], m.source_sha)
            self.assertEqual(facts['host_simulator_diagnostics']['session_id'], facts['name'])
            self.assertEqual(facts['reason'], 'inventory timeout')
            self.assertEqual(m.probes, 0)
            self.assertEqual(facts['cleanup_status'], 'verified-absent')
            m.assert_control_cleaned()

    def test_diagnostic_failure_cannot_replace_inventory_failure_or_skip_cleanup(self):
        with tempfile.TemporaryDirectory() as raw:
            m = ControlModel(Path(raw), 'inventory-timeout')
            m.report['commands'].append({'name': 'control-listapps', 'outcome': 'uncertain-after-timeout'})
            with patch.object(product, 'capture_host_simulator_diagnostics', side_effect=OSError('diagnostic unavailable')) as collector:
                m.execute(capture_diagnostics=collector)
            facts = m.report['control']
            self.assertEqual(facts['reason'], 'inventory timeout')
            self.assertIn('diagnostic unavailable', facts['host_diagnostic_error'])
            self.assertEqual(m.probes, 0)
            self.assertEqual(facts['cleanup_status'], 'verified-absent')
            m.assert_control_cleaned()

    def test_boot_or_uncertain_cleanup_stops_the_experiment(self):
        for failure in ('control-bootstatus', 'control-shutdown', 'control-delete', 'cleanup-query', 'cleanup-present'):
            with self.subTest(failure=failure), tempfile.TemporaryDirectory() as raw:
                m = ControlModel(Path(raw), failure); m.execute()
                self.assertEqual(m.probes, 0)
                self.assertEqual(m.report['status'], 'control-environment-blocked')
                self.assertTrue((m.devices / m.foreign).exists())
                for name in ('control-shutdown', 'control-delete'):
                    self.assertEqual(sum(c[0] == name for c in m.commands), 1)

    def test_unknown_create_does_not_guess_a_uuid_or_start_the_product(self):
        with tempfile.TemporaryDirectory() as raw:
            m = ControlModel(Path(raw), 'create-timeout'); m.execute()
            self.assertEqual(m.probes, 0)
            self.assertEqual(m.report['control']['cleanup_status'], 'creation-outcome-uncertain')
            self.assertFalse(any(c[0] in ('control-shutdown', 'control-delete') for c in m.commands))

    def test_product_failure_or_changed_identity_cannot_be_promoted_by_control_success(self):
        for changes, exit_code in [({}, 2), ({'status': 'blocked'}, 0), ({'head': 'f' * 40}, 0),
                                   ({'selected_runtime': 'different'}, 0),
                                   ({'selected_device_type': 'different'}, 0),
                                   ({'cleanup_status': 'failed'}, 0), ({'synthetic_input_unchanged': False}, 0),
                                   ({'package_bytes_unchanged': False}, 0)]:
            with self.subTest(changes=changes), tempfile.TemporaryDirectory() as raw:
                m = ControlModel(Path(raw))
                def probe(runtime, device):
                    code, result = m.probe(runtime, device); return exit_code, {**result, **changes}
                m.execute(probe)
                self.assertEqual(m.probes, 1)
                self.assertEqual(m.report['status'], 'product-probe-not-accepted')

    def test_product_cleanup_failure_preserves_verified_admission_observation(self):
        with tempfile.TemporaryDirectory() as raw:
            m = ControlModel(Path(raw))
            observed = {'source_head': m.source_sha, 'session_id': 'owned-product-session',
                        'admission': 'verified'}
            def probe(runtime, device):
                _, result = m.probe(runtime, device)
                return 1, {**result, 'status': 'native-validation-passed-cleanup-failed',
                           'cleanup_status': 'failed', 'stage_observations': observed}
            m.execute(probe)
            self.assertEqual(m.probes, 1)
            self.assertEqual(m.report['product_probe_exit_code'], 1)
            self.assertEqual(m.report['status'], 'product-probe-not-accepted')
            self.assertEqual(m.report['product_result']['cleanup_status'], 'failed')
            self.assertEqual(m.report['product_observations']['stage_observations'], observed)
            self.assertNotIn('product_admission', m.report)


if __name__ == '__main__':
    unittest.main()
