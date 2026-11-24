#!/usr/bin/env python3
"""Mount registered Models/Stuff build storage at the same stable path.
No arguments: mount whichever registered drive is attached (keep current if mounted).
--init /Volumes/Stuff: create/register a separate APFS image without erasing the drive.
The two drives do NOT synchronize. Eject XcodeBuilds before ejecting its physical drive.
"""
import fcntl
import json
import os
from pathlib import Path
import plistlib
import stat
import subprocess
import sys
import time
import uuid
from contextlib import contextmanager

os.environ['PATH'] = '/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin'
BASE = Path.home() / 'Library/Application Support/XcodeStorage'
CONFIG = BASE / 'volumes.json'
MOUNT = Path('/Volumes/XcodeBuilds')


def info(path):
    p = subprocess.run(['/usr/sbin/diskutil', 'info', '-plist', str(path)], capture_output=True, timeout=30)
    return plistlib.loads(p.stdout) if p.returncode == 0 else {}


def initialize(drive, config):
    drive = Path(drive).resolve()
    d = info(drive)
    if str(drive) != d.get('MountPoint') or d.get('Internal') is not False:
        raise RuntimeError('Expected the mount point of a connected external drive')
    if not d.get('VolumeUUID') or d.get('Writable') is False:
        raise RuntimeError('Drive must have a volume UUID and be writable')
    if any(v['drive_uuid'] == d['VolumeUUID'] for v in config['volumes']):
        raise RuntimeError('This drive is already registered')
    image = drive / 'XcodeBuilds.sparsebundle'
    if image.exists():
        raise RuntimeError(f'Refusing to overwrite existing {image}')
    if os.statvfs(drive).f_bavail * os.statvfs(drive).f_frsize < 20 * 1024**3:
        raise RuntimeError('Need at least 20 GiB free on the external drive')
    subprocess.run(['/usr/bin/hdiutil', 'create', '-size', '250g', '-type', 'SPARSEBUNDLE',
                    '-fs', 'APFS', '-volname', 'XcodeBuilds', str(image)], check=True)
    temporary = Path('/Volumes/XcodeBuilds-Setup-' + uuid.uuid4().hex[:8])
    subprocess.run(['/usr/bin/hdiutil', 'attach', str(image), '-mountpoint', str(temporary),
                    '-nobrowse', '-noautoopen'], check=True)
    try:
        volume = info(temporary)
        (temporary / '.metadata_never_index').touch()
        user_root = Path(os.environ.get('XCODE_STORAGE_USER') or os.getlogin())
        root = temporary / user_root
        folders = {'DerivedData', 'Archives', 'SwiftPM', 'Runner', 'Projects/tomis/build',
                   'TemporaryBuilds/tomis-dd', 'TemporaryBuilds/tomis-dd-device',
                   'TemporaryBuilds/tomis-native-ui-dd', 'TemporaryBuilds/tomis-retirement-derived',
                   'TemporaryBuilds/wc-dd'}
        log = BASE / 'migrations.jsonl'
        if log.exists():
            for line in log.read_text().splitlines():
                destination = Path(json.loads(line)['destination'])
                folders.add(str(destination.relative_to(MOUNT / user_root)))
        for folder in folders:
            (root / folder).mkdir(parents=True, exist_ok=True)
        root.chmod(0o700)
        config['volumes'].append({'name': drive.name, 'drive': str(drive),
                                 'drive_uuid': d['VolumeUUID'], 'image': str(image),
                                 'volume_uuid': volume['VolumeUUID']})
        replacement = CONFIG.with_suffix('.new')
        replacement.write_text(json.dumps(config, indent=2) + '\n')
        replacement.replace(CONFIG)
    finally:
        subprocess.run(['/usr/bin/hdiutil', 'detach', str(temporary)], check=True)
    print(f'Registered {drive}. Its cache is initially empty; no files were copied from Models.')


@contextmanager
def mount_lock():
    """Serialize launchd/manual callers without treating an in-progress mount as ready."""
    fd = os.open(BASE / 'mount.lock', os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        deadline = time.monotonic() + 10
        while True:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                if time.monotonic() >= deadline:
                    raise RuntimeError('Another storage operation is running; retry after it finishes')
                time.sleep(0.2)
        yield
    finally:
        os.close(fd)


def registered_drive(volume):
    drive = info(volume['drive'])
    image = Path(volume['image'])
    return (drive.get('VolumeUUID') == volume['drive_uuid']
            and drive.get('MountPoint') == volume['drive']
            and drive.get('Internal') is False
            and image.is_dir()
            and image.resolve().is_relative_to(Path(volume['drive']).resolve()))


def verify_mount(volume):
    current = info(MOUNT)
    if (current.get('MountPoint') != str(MOUNT)
            or current.get('VolumeUUID') != volume['volume_uuid']
            or current.get('FilesystemType') != 'apfs'
            or current.get('WritableVolume') is not True):
        raise RuntimeError('Build storage is not the registered, writable APFS mount')
    if not registered_drive(volume):
        raise RuntimeError('Build storage is not backed by its registered external drive')


def check_mountpoint():
    """Allow only the empty, user-owned non-writable safety directory, never user data."""
    # macOS search/event-only descriptors can pin an execute-only guard without
    # granting read first. Never chmod the path: a mount can replace it meanwhile.
    search_only = getattr(os, 'O_SEARCH', os.O_EVTONLY)
    try:
        fd = os.open(MOUNT, search_only | os.O_DIRECTORY | os.O_NOFOLLOW)
    except FileNotFoundError:
        return
    except OSError as error:
        raise RuntimeError(f'Refusing to mount over existing path {MOUNT}') from error
    try:
        metadata = os.fstat(fd)
        mode = stat.S_IMODE(metadata.st_mode)
        if (not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.getuid()
                or mode & 0o222):
            raise RuntimeError(f'Refusing to mount over existing path {MOUNT}')
        # Add read, never write, and inspect relative to the pinned directory.
        try:
            os.fchmod(fd, mode | stat.S_IRUSR)
            readable = os.open('.', os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
            try:
                if os.listdir(readable):
                    raise RuntimeError(f'Refusing to hide data in {MOUNT}')
            finally:
                os.close(readable)
        finally:
            os.fchmod(fd, mode)
    finally:
        os.close(fd)


def attached_image(volume):
    result = subprocess.run(['/usr/bin/hdiutil', 'info', '-plist'],
                            capture_output=True, check=True, timeout=30)
    images = plistlib.loads(result.stdout).get('images', [])
    for image in images:
        if image.get('image-path') == volume['image']:
            return image
    return None


def mount_volume(volume):
    image = attached_image(volume)
    if image is not None:
        entities = image.get('system-entities', [])
        if any(entity.get('mount-point') for entity in entities):
            raise RuntimeError('Registered image is already mounted elsewhere; leaving it untouched')
        # A previously attached image can survive unplug/replug with a stale backing-file handle.
        # Try the existing volume first; detach/reattach only this unmounted registered image.
        result = subprocess.run(['/usr/sbin/diskutil', 'mount', '-mountPoint', str(MOUNT),
                                 volume['volume_uuid']], capture_output=True, timeout=30)
        if result.returncode == 0:
            verify_mount(volume)
            return
        image = attached_image(volume)
        if image is None:
            raise RuntimeError('Image attachment changed during recovery; retry')
        entities = image.get('system-entities', [])
        if any(entity.get('mount-point') for entity in entities):
            raise RuntimeError('Image became mounted during recovery; refusing to detach it')
        device = next((entity.get('dev-entry') for entity in entities
                       if entity.get('content-hint') == 'GUID_partition_scheme'), None)
        if not device or not device.startswith('/dev/disk') or not device[9:].isdigit():
            raise RuntimeError('Cannot identify the registered image device safely')
        print(f'Recovering stale attachment of {volume["image"]}', flush=True)
        subprocess.run(['/usr/bin/hdiutil', 'detach', device], check=True, timeout=30)
    subprocess.run(['/usr/bin/hdiutil', 'attach', volume['image'], '-mountpoint', str(MOUNT),
                    '-nobrowse', '-noautoopen'], check=True, timeout=180)
    verify_mount(volume)


def main():
    with mount_lock():
        mount_registered_storage()


def mount_registered_storage():
    config = json.loads(CONFIG.read_text())
    if len(sys.argv) == 3 and sys.argv[1] == '--init':
        initialize(sys.argv[2], config)
        return
    if len(sys.argv) != 1:
        raise RuntimeError('Usage: mount-xcode-storage [--init /Volumes/Stuff]')
    current = info(MOUNT)
    if current.get('MountPoint') == str(MOUNT):
        for volume in config['volumes']:
            if volume['volume_uuid'] == current.get('VolumeUUID'):
                verify_mount(volume)
                return
        raise RuntimeError(f'{MOUNT} is occupied by an unregistered volume')
    check_mountpoint()
    for volume in config['volumes']:
        if registered_drive(volume):
            mount_volume(volume)
            return
    raise RuntimeError('No registered build drive attached; connect Models or initialized Stuff. No internal fallback created.')


if __name__ == '__main__':
    try:
        main()
    except Exception as e:
        print(f'Xcode storage: {e}', file=sys.stderr)
        sys.exit(1)
