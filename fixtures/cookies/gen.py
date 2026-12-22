"""Regenerates the SQLite fixtures for src/cookies_browser (run from anywhere: python3 -I fixtures/cookies/gen.py).

Needs Python's sqlite3 module and the openssl CLI (for the Chromium values). All cookie values are made up.
"""
import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))


def fresh(name):
    for suffix in ('', '-wal', '-shm', '-journal'):
        try:
            os.remove(os.path.join(HERE, name + suffix))
        except FileNotFoundError:
            pass
    return os.path.join(HERE, name)


def basic():
    path = fresh('basic.sqlite')
    con = sqlite3.connect(path)
    con.execute('PRAGMA page_size=1024')
    con.execute('PRAGMA user_version=7')
    con.execute('CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, n, data BLOB)')
    con.execute('INSERT INTO t (name, n) VALUES (?, ?)', ('row 1', 1_000_000_000_001))
    con.execute('INSERT INTO t (name, n) VALUES (?, ?)', ('row 2', 2.5))
    con.execute('INSERT INTO t (name, n) VALUES (?, ?)', ('row 3', -3))
    for i in range(4, 301):
        con.execute('INSERT INTO t (name, n, data) VALUES (?, ?, ?)', (f'row {i}', i, b'x' * 20))
    con.execute("ALTER TABLE t ADD COLUMN added TEXT")
    con.execute('INSERT INTO t (name, data, added) VALUES (?, ?, ?)',
                ('big', bytes(i % 251 for i in range(10_000)), 'later'))
    con.execute('CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR)')
    con.execute("INSERT INTO meta VALUES ('version', '24')")
    con.commit()
    con.close()


def wal():
    path = fresh('wal.sqlite')
    con = sqlite3.connect(path, isolation_level=None)
    con.execute('PRAGMA page_size=1024')
    con.execute('PRAGMA journal_mode=WAL')
    con.execute('PRAGMA wal_autocheckpoint=0')
    con.execute('CREATE TABLE c (id INTEGER PRIMARY KEY, name TEXT, pad TEXT)')
    con.execute("INSERT INTO c (name) VALUES ('a'), ('b')")
    con.execute('PRAGMA wal_checkpoint(TRUNCATE)')
    for i in range(50):
        con.execute('INSERT INTO c (name, pad) VALUES (?, ?)', (f'w{i}', 'p' * 100))
    con.execute("UPDATE c SET name = 'a-updated' WHERE name = 'a'")
    # A transaction left open whose pages spill into the WAL with no commit frame.
    con.execute('PRAGMA cache_size=1')
    con.execute('BEGIN')
    for i in range(40):
        con.execute('INSERT INTO c (name, pad) VALUES (?, ?)', (f'uncommitted{i}', 'q' * 300))
    shutil.copy(path, path + '.copy')
    shutil.copy(path + '-wal', path + '-wal.copy')
    con.execute('ROLLBACK')
    con.close()
    for suffix in ('-shm',):
        try:
            os.remove(path + suffix)
        except FileNotFoundError:
            pass
    os.replace(path + '.copy', path)
    os.replace(path + '-wal.copy', path + '-wal')


def aes_cbc(key, plaintext):
    return subprocess.run(
        ['openssl', 'enc', '-aes-128-cbc', '-K', key.hex(), '-iv', '20' * 16],
        input=plaintext, stdout=subprocess.PIPE, check=True).stdout


def chromium():
    path = fresh('chromium.sqlite')
    v10 = hashlib.pbkdf2_hmac('sha1', b'peanuts', b'saltysalt', 1, 16)
    v11 = hashlib.pbkdf2_hmac('sha1', b'test keyring password', b'saltysalt', 1, 16)
    con = sqlite3.connect(path)
    con.execute('PRAGMA page_size=1024')
    con.execute(
        'CREATE TABLE cookies(creation_utc INTEGER NOT NULL,host_key TEXT NOT NULL,top_frame_site_key TEXT NOT NULL,'
        'name TEXT NOT NULL,value TEXT NOT NULL,encrypted_value BLOB NOT NULL,path TEXT NOT NULL,'
        'expires_utc INTEGER NOT NULL,is_secure INTEGER NOT NULL,is_httponly INTEGER NOT NULL,'
        'UNIQUE (host_key, top_frame_site_key, name, path))')
    con.execute('CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR)')
    con.execute("INSERT INTO meta VALUES ('version', '24')")
    rows = [
        ('.example.com', 'V10', b'v10' + aes_cbc(v10, hashlib.sha256(b'.example.com').digest() + b'value-ten'), '', 1),
        ('www.example.com', 'V11', b'v11' + aes_cbc(v11, hashlib.sha256(b'www.example.com').digest() + b'value-eleven'), '', 0),
        ('.example.org', 'PLAIN', b'', 'plain-value', 0),
    ]
    # 13_400_000_000_000_000 us after 1601 = 1_755_526_400 (2025-08-18) in Unix seconds.
    for i, (host, name, enc, value, secure) in enumerate(rows):
        con.execute('INSERT INTO cookies VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)',
                    (i, host, '', name, value, enc, '/', 13_400_000_000_000_000 if i == 0 else 0, secure, 0))
    con.commit()
    con.close()


def firefox():
    os.makedirs(os.path.join(HERE, 'firefox'), exist_ok=True)
    path = os.path.join(HERE, 'firefox', 'cookies.sqlite')
    for suffix in ('', '-wal', '-shm'):
        try:
            os.remove(path + suffix)
        except FileNotFoundError:
            pass
    con = sqlite3.connect(path)
    con.execute('PRAGMA page_size=1024')
    con.execute('PRAGMA user_version=16')
    con.execute(
        "CREATE TABLE moz_cookies (id INTEGER PRIMARY KEY, originAttributes TEXT NOT NULL DEFAULT '', name TEXT, "
        "value TEXT, host TEXT, path TEXT, expiry INTEGER, lastAccessed INTEGER, creationTime INTEGER, "
        "isSecure INTEGER, isHttpOnly INTEGER, inBrowserElement INTEGER DEFAULT 0, sameSite INTEGER DEFAULT 0, "
        "schemeMap INTEGER DEFAULT 0, isPartitionedAttributeSet INTEGER DEFAULT 0, "
        "CONSTRAINT moz_uniqueid UNIQUE (name, host, path, originAttributes))")
    rows = [
        ('', 'none', 'no-container', '.example.com'),
        ('^userContextId=1', 'personal', 'in-personal', '.example.com'),
        ('^userContextId=2&partitionKey=%28https%2Cexample.net%29', 'work', 'in-work', 'www.example.com'),
        ('^userContextId=11', 'eleven', 'in-eleven', '.example.com'),
    ]
    for attrs, name, value, host in rows:
        con.execute('INSERT INTO moz_cookies (originAttributes, name, value, host, path, expiry, isSecure, isHttpOnly) '
                    'VALUES (?, ?, ?, ?, ?, ?, ?, ?)', (attrs, name, value, host, '/', 1_755_526_400_000, 1, 0))
    con.commit()
    con.close()
    identities = [
        {'userContextId': 1, 'public': True, 'icon': 'fingerprint', 'color': 'blue',
         'l10nID': 'userContextPersonal.label', 'accessKey': 'userContextPersonal.accesskey', 'telemetryId': 1},
        {'userContextId': 2, 'public': True, 'icon': 'briefcase', 'color': 'orange', 'name': 'Work stuff',
         'telemetryId': 2},
        {'userContextId': 4294967295, 'public': False, 'icon': '', 'color': '',
         'name': 'userContextIdInternal.thumbnail', 'accessKey': ''},
        {'userContextId': 11, 'public': True, 'icon': 'circle', 'color': 'red', 'name': 'Eleven'},
    ]
    with open(os.path.join(HERE, 'firefox', 'containers.json'), 'w') as f:
        json.dump({'version': 5, 'lastUserContextId': 11, 'identities': identities}, f, separators=(',', ':'))
        f.write('\n')


if __name__ == '__main__':
    basic()
    wal()
    chromium()
    firefox()
    sys.exit(0)
