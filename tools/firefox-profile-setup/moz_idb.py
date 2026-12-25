"""Reads an extension's storage.local from Firefox's IndexedDB backend.

Firefox keeps storage.local in an IndexedDB database of the extension's
origin in a reserved user context. Each record's key is an IndexedDB key
(dom/indexedDB/Key.cpp) and its value a snappy-compressed SpiderMonkey
structured clone (js/src/vm/StructuredClone.cpp).

Only what JSON can represent is decoded: objects, arrays, strings,
numbers, booleans and null. Anything else (Map, Date, typed arrays,
blobs, BigInt, boxed primitives) raises DecodeError, so a caller never
writes back a lossy copy. undefined follows JSON.stringify: an object
property holding it is dropped, an array element becomes null.
"""

import math
import os
import sqlite3
import struct

import cramjam

# The reserved user context of storage.local (ExtensionStorageIDB.sys.mjs).
STORAGE_USER_CONTEXT_ID = 4294967295
IDB_NAME = "webExtensions-storage-local"
IDB_STORE = "storage-local-data"
# The database file name Firefox derives from IDB_NAME.
IDB_FILE = "3647222921wleabcEoxlt-eengsairo.sqlite"


class DecodeError(Exception):
    pass


def origin_dir(profile_dir, uuid):
    return os.path.join(
        profile_dir,
        "storage",
        "default",
        f"moz-extension+++{uuid}^userContextId={STORAGE_USER_CONTEXT_ID}",
    )


def database_path(profile_dir, uuid):
    return os.path.join(origin_dir(profile_dir, uuid), "idb", IDB_FILE)


# IndexedDB keys.

KEY_STRING = 0x30


def decode_string_key(buf):
    """A string key; other key types raise DecodeError."""
    buf = bytes(buf)
    if not buf or buf[0] != KEY_STRING:
        raise DecodeError(f"unsupported IndexedDB key type {buf[:1].hex() or 'empty'}")
    units = []
    i = 1
    while i < len(buf) and buf[i] != 0:
        b = buf[i]
        if b & 0x80 == 0:
            units.append(b - 1)
            i += 1
        elif b & 0x40 == 0:
            if i + 1 >= len(buf):
                raise DecodeError("truncated IndexedDB key")
            units.append((((b << 8) | buf[i + 1]) & 0x3FFF) + 0x7F)
            i += 2
        else:
            c = b << 16
            if i + 1 < len(buf):
                c |= buf[i + 1] << 8
            if i + 2 < len(buf):
                c |= buf[i + 2]
            units.append((c >> 6) & 0xFFFF)
            i += 3
    return struct.pack(f"<{len(units)}H", *units).decode("utf-16-le", "surrogatepass")


# Structured clones.

FLOAT_MAX = 0xFFF00000
TAG_HEADER = 0xFFF10000
TAG_NULL = 0xFFFF0000
TAG_UNDEFINED = 0xFFFF0001
TAG_BOOLEAN = 0xFFFF0002
TAG_INT32 = 0xFFFF0003
TAG_STRING = 0xFFFF0004
TAG_ARRAY = 0xFFFF0007
TAG_OBJECT = 0xFFFF0008
TAG_BACK_REFERENCE = 0xFFFF000D
TAG_END_OF_KEYS = 0xFFFF0013
TAG_TRANSFER_MAP_HEADER = 0xFFFF0200

UNDEFINED = object()


class _Reader:
    def __init__(self, data):
        self.data = data
        self.pos = 0
        # Every object read so far, in order: what back references index.
        self.objects = []

    def pair(self):
        if self.pos + 8 > len(self.data):
            raise DecodeError("truncated structured clone")
        (word,) = struct.unpack_from("<Q", self.data, self.pos)
        self.pos += 8
        return word >> 32, word & 0xFFFFFFFF, word

    def peek_tag(self):
        if self.pos + 8 > len(self.data):
            raise DecodeError("truncated structured clone")
        return struct.unpack_from("<Q", self.data, self.pos)[0] >> 32

    def string(self, info):
        length = info & 0x7FFFFFFF
        latin1 = bool(info & 0x80000000)
        size = length if latin1 else length * 2
        if self.pos + size > len(self.data):
            raise DecodeError("truncated string")
        raw = self.data[self.pos : self.pos + size]
        self.pos += (size + 7) & ~7
        return raw.decode("latin-1") if latin1 else raw.decode("utf-16-le", "surrogatepass")

    def value(self):
        tag, info, word = self.pair()
        if tag < FLOAT_MAX:
            value = struct.unpack("<d", struct.pack("<Q", word))[0]
            if not math.isfinite(value):
                raise DecodeError("non-finite number")
            return value
        if tag == TAG_NULL:
            return None
        if tag == TAG_UNDEFINED:
            return UNDEFINED
        if tag == TAG_BOOLEAN:
            return bool(info)
        if tag == TAG_INT32:
            return info - (1 << 32) if info & 0x80000000 else info
        if tag == TAG_STRING:
            return self.string(info)
        if tag == TAG_OBJECT:
            obj = {}
            self.objects.append(obj)
            self.members(obj)
            return obj
        if tag == TAG_ARRAY:
            arr = [None] * info
            self.objects.append(arr)
            self.members(arr)
            return arr
        if tag == TAG_BACK_REFERENCE:
            if info >= len(self.objects):
                raise DecodeError("back reference to an unknown object")
            return self.objects[info]
        raise DecodeError(f"unsupported structured clone tag {tag:#x}")

    def members(self, container):
        while True:
            if self.peek_tag() == TAG_END_OF_KEYS:
                self.pos += 8
                return
            key = self.value()
            value = self.value()
            if isinstance(container, list):
                if not isinstance(key, int) or isinstance(key, bool) or key < 0:
                    raise DecodeError("array with a non-index property")
                if key >= len(container):
                    container.extend([None] * (key + 1 - len(container)))
                container[key] = None if value is UNDEFINED else value
            else:
                if isinstance(key, bool) or not isinstance(key, (str, int)):
                    raise DecodeError("object property key is not a string or integer")
                if value is not UNDEFINED:
                    container[str(key)] = value


def decode_clone(data):
    """The JSON value of one serialized structured clone."""
    reader = _Reader(bytes(data))
    if reader.peek_tag() == TAG_HEADER:
        reader.pos += 8
    if reader.peek_tag() == TAG_TRANSFER_MAP_HEADER:
        raise DecodeError("structured clone with a transfer map")
    value = reader.value()
    _check_acyclic(value, set())
    return value


def _check_acyclic(value, ancestors):
    if isinstance(value, (dict, list)):
        if id(value) in ancestors:
            raise DecodeError("cyclic value")
        ancestors.add(id(value))
        for child in value.values() if isinstance(value, dict) else value:
            _check_acyclic(child, ancestors)
        ancestors.discard(id(value))


def _record_value(db_path, data, file_ids):
    if file_ids is None:
        return decode_clone(cramjam.snappy.decompress_raw(bytes(data)))
    # A large value lives in the database's .files directory, as a
    # framed snappy stream; ".<n>" names it. Values with blobs or files
    # inside them list further ids and are not supported.
    if not (isinstance(file_ids, str) and file_ids.startswith(".") and file_ids[1:].isdigit()):
        raise DecodeError(f"unsupported file reference {file_ids!r}")
    files_dir = db_path.removesuffix(".sqlite") + ".files"
    with open(os.path.join(files_dir, file_ids[1:]), "rb") as f:
        return decode_clone(cramjam.snappy.decompress(f.read()))


def read_storage(db_path):
    """storage.local of one extension, as a dict of JSON values."""
    try:
        conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    except sqlite3.Error as e:
        raise DecodeError(f"{db_path}: {e}")
    try:
        rows = conn.execute(
            "SELECT d.key, d.data, d.file_ids FROM object_data d"
            " JOIN object_store s ON s.id = d.object_store_id WHERE s.name = ?",
            (IDB_STORE,),
        ).fetchall()
    except sqlite3.Error as e:
        raise DecodeError(f"{db_path}: {e}")
    finally:
        conn.close()
    result = {}
    for key, data, file_ids in rows:
        name = decode_string_key(key)
        try:
            value = _record_value(db_path, data, file_ids)
        except (DecodeError, cramjam.DecompressionError, OSError) as e:
            raise DecodeError(f"{db_path}: key {name!r}: {e}")
        if value is not UNDEFINED:
            result[name] = value
    return result
