"""Offline storage-recovery regressions. No disk commands or real mounts are performed."""
import importlib.util
import json
import os
from pathlib import Path
import plistlib
import stat
import subprocess
import tempfile
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location(
    'mount_storage', Path(__file__).with_name('mount-xcode-storage.py'))
storage = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(storage)


class StorageRecoveryTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.mount = self.root / 'XcodeBuilds'
        self.drive = self.root / 'External'
        self.image = self.drive / 'XcodeBuilds.sparsebundle'
        self.image.mkdir(parents=True)
        self.volume = {
            'drive': str(self.drive), 'drive_uuid': 'external-uuid',
            'image': str(self.image), 'volume_uuid': 'build-uuid',
        }
        self.config = self.root / 'volumes.json'
        self.config.write_text(json.dumps({'volumes': [self.volume]}))
        self.mounted = False
        self.attached = False
        self.other_mount = False
        self.mount_succeeds = False
        self.external = True
        self.writable = True
        self.result_uuid = 'build-uuid'
        self.commands = []
        self.fail_attach = False
        for name, value in [('BASE', self.root), ('CONFIG', self.config), ('MOUNT', self.mount)]:
            patcher = patch.object(storage, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        patcher = patch.object(storage, 'info', side_effect=self.info)
        patcher.start()
        self.addCleanup(patcher.stop)
        patcher = patch.object(storage.subprocess, 'run', side_effect=self.run_command)
        patcher.start()
        self.addCleanup(patcher.stop)
        patcher = patch.object(storage.sys, 'argv', ['mount-xcode-storage'])
        patcher.start()
        self.addCleanup(patcher.stop)

    def info(self, path):
        if str(path) == str(self.drive):
            return {'VolumeUUID': 'external-uuid', 'MountPoint': str(self.drive),
                    'Internal': not self.external}
        if str(path) == str(self.mount) and self.mounted:
            return {'VolumeUUID': self.result_uuid, 'MountPoint': str(self.mount),
                    'FilesystemType': 'apfs', 'WritableVolume': self.writable}
        return {}

    def run_command(self, command, **kwargs):
        self.commands.append(command)
        output = b''
        code = 0
        if command[:3] == ['/usr/bin/hdiutil', 'info', '-plist']:
            entities = [{'content-hint': 'GUID_partition_scheme', 'dev-entry': '/dev/disk42'}]
            if self.other_mount:
                entities.append({'dev-entry': '/dev/disk43s1', 'mount-point': '/other'})
            images = [{'image-path': str(self.image), 'system-entities': entities}] if self.attached else []
            output = plistlib.dumps({'images': images})
        elif command[:2] == ['/usr/sbin/diskutil', 'mount']:
            self.mounted = self.mount_succeeds
            code = 0 if self.mount_succeeds else 1
        elif command[:2] == ['/usr/bin/hdiutil', 'detach']:
            self.attached = False
        elif command[:2] == ['/usr/bin/hdiutil', 'attach']:
            if self.fail_attach:
                raise subprocess.CalledProcessError(1, command)
            self.attached = True
            self.mounted = True
        else:
            self.fail(f'Unexpected disk command: {command}')
        return subprocess.CompletedProcess(command, code, output, b'')

    def mutations(self):
        return [command for command in self.commands if command[1] != 'info']

    def test_healthy_mount_is_idempotent(self):
        self.mounted = True
        storage.main()
        storage.main()
        self.assertEqual(self.commands, [])

    def test_unattached_image_is_attached_without_creating_mountpoint(self):
        storage.main()
        self.assertEqual([command[1] for command in self.mutations()], ['attach'])
        self.assertFalse(self.mount.exists())

    def test_empty_execute_only_guard_is_preserved(self):
        self.mount.mkdir(mode=0o111)
        try:
            storage.main()
            self.assertEqual(stat.S_IMODE(self.mount.stat().st_mode), 0o111)
            self.assertEqual([command[1] for command in self.mutations()], ['attach'])
        finally:
            self.mount.chmod(0o700)

    def test_guard_replaced_during_inspection_keeps_new_root_permissions(self):
        self.mount.mkdir(mode=0o111)
        original = self.root / 'original-guard'
        list_directory = os.listdir

        def replace_mountpoint(fd):
            entries = list_directory(fd)
            self.mount.rename(original)
            self.mount.mkdir(mode=0o750)
            return entries

        try:
            with patch.object(storage.os, 'listdir', side_effect=replace_mountpoint):
                storage.check_mountpoint()
            self.assertEqual(stat.S_IMODE(original.stat().st_mode), 0o111)
            self.assertEqual(stat.S_IMODE(self.mount.stat().st_mode), 0o750)
            self.assertEqual(self.commands, [])
        finally:
            for path in (original, self.mount):
                if path.exists():
                    path.chmod(0o700)

    def test_nonempty_guard_is_never_hidden(self):
        self.mount.mkdir()
        (self.mount / 'preserve').write_text('user data')
        self.mount.chmod(0o111)
        try:
            with self.assertRaisesRegex(RuntimeError, 'hide data'):
                storage.main()
            self.assertEqual(stat.S_IMODE(self.mount.stat().st_mode), 0o111)
            self.assertEqual(self.commands, [])
        finally:
            self.mount.chmod(0o700)
        self.assertEqual((self.mount / 'preserve').read_text(), 'user data')

    def test_writable_directory_is_not_an_internal_fallback(self):
        self.mount.mkdir()
        with self.assertRaisesRegex(RuntimeError, 'existing path'):
            storage.main()
        self.assertEqual(self.commands, [])

    def test_symlink_mountpoint_is_rejected(self):
        self.mount.symlink_to(self.drive, target_is_directory=True)
        with self.assertRaisesRegex(RuntimeError, 'existing path'):
            storage.main()
        self.assertEqual(self.commands, [])

    def test_attached_volume_mounts_without_reattaching(self):
        self.attached = True
        self.mount_succeeds = True
        storage.main()
        self.assertEqual([command[1] for command in self.mutations()], ['mount'])
        self.assertEqual(self.mutations()[0][-1], 'build-uuid')

    def test_stale_attachment_recovers_without_recreating_image(self):
        self.attached = True
        storage.main()
        commands = self.mutations()
        self.assertEqual([command[1] for command in commands], ['mount', 'detach', 'attach'])
        self.assertEqual(commands[1], ['/usr/bin/hdiutil', 'detach', '/dev/disk42'])
        self.assertNotIn('-force', sum(commands, []))
        self.assertTrue(self.image.is_dir())

    def test_image_mounted_elsewhere_is_never_detached(self):
        self.attached = True
        self.other_mount = True
        with self.assertRaisesRegex(RuntimeError, 'mounted elsewhere'):
            storage.main()
        self.assertEqual(self.mutations(), [])

    def test_no_external_drive_never_creates_fallback(self):
        self.external = False
        with self.assertRaisesRegex(RuntimeError, 'No registered build drive'):
            storage.main()
        self.assertFalse(self.mount.exists())
        self.assertEqual(self.commands, [])

    def test_wrong_mounted_uuid_is_rejected(self):
        self.mounted = True
        self.result_uuid = 'unexpected-uuid'
        with self.assertRaisesRegex(RuntimeError, 'unregistered volume'):
            storage.main()
        self.assertEqual(self.commands, [])

    def test_read_only_mount_is_rejected(self):
        self.mounted = True
        self.writable = False
        with self.assertRaisesRegex(RuntimeError, 'writable APFS'):
            storage.main()
        self.assertEqual(self.commands, [])

    def test_attach_failure_never_initializes_or_deletes_image(self):
        self.fail_attach = True
        with self.assertRaises(subprocess.CalledProcessError):
            storage.main()
        self.assertEqual([command[1] for command in self.mutations()], ['attach'])
        self.assertTrue(self.image.is_dir())

    def test_image_becoming_mounted_during_recovery_is_not_detached(self):
        self.attached = True
        original_run = self.run_command

        def race(command, **kwargs):
            result = original_run(command, **kwargs)
            if command[:2] == ['/usr/sbin/diskutil', 'mount']:
                self.other_mount = True
            return result

        with patch.object(storage.subprocess, 'run', side_effect=race):
            with self.assertRaisesRegex(RuntimeError, 'became mounted'):
                storage.main()
        self.assertEqual([command[1] for command in self.mutations()], ['mount'])

    def test_reattached_wrong_uuid_is_rejected(self):
        self.result_uuid = 'wrong-volume'
        with self.assertRaisesRegex(RuntimeError, 'registered, writable APFS'):
            storage.main()
        self.assertEqual([command[1] for command in self.mutations()], ['attach'])

    def test_image_symlink_to_internal_storage_is_rejected(self):
        self.image.rmdir()
        internal = self.root / 'InternalImage'
        internal.mkdir()
        self.image.symlink_to(internal, target_is_directory=True)
        with self.assertRaisesRegex(RuntimeError, 'No registered build drive'):
            storage.main()
        self.assertEqual(self.commands, [])

    def test_concurrent_caller_does_not_enter_mount_operation(self):
        self.mounted = True
        with storage.mount_lock():
            with patch.object(storage.time, 'monotonic', side_effect=[0, 11]):
                with self.assertRaisesRegex(RuntimeError, 'Another storage operation'):
                    storage.main()
        self.assertEqual(self.commands, [])
        # Closing the owner descriptor releases the lock for the next invocation.
        storage.main()


if __name__ == '__main__':
    unittest.main()
