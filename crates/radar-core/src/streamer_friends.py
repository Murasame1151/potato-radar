# -*- coding: utf-8 -*-
# 海猴通鉴 (potato-radar): writes the user's friends, his contact groups and his 黑名单 to friends.json beside this file,
# for the radar's 主播模式 (docs/streamer-mode.md) and 小本本's 导入好友分组 (docs/notes.md). Installed by the radar
# (小本本 asks the user first), reads only; hooks nothing (StreamerMode refuses to install over a method another mod
# has wrapped).
#
# Sandbox (a probe on 15.11, 2026-12-15): Python 2.7, few builtins, `os` and `json` not importable; `os` is reached
# through xml.sax.saxutils, the real __import__ through os.sys.modules, as TTaroModUtils and the probe do.
#
# The friends group is where StreamerMode reads it; 黑名单 is group_IDS_GROUP_TITLE_IGNOR_LIST and a group of the
# user's own `group_<its name>`, a contact's name `accountName.name` (read off the real game, 15.11, 2026-12-17).
#
# Read once in port, then never again (user, 2026-12-17: "不用实时好友，就进港后读一遍就行"; a game with the old
# every-30-seconds read and its diagnostics hung): looked at every few seconds, with nothing walked, until the
# friends group is there, then written when two looks agree (the list may still be filling in), and stopped.

API_VERSION = 'API_v1.0'
MOD_NAME = 'PotatoRadarFriends'
POLL = 5.0
FRIENDS = 'group_IDS_CHAT_GROUP_FRIENDS'
BLACK = ['group_IDS_GROUP_TITLE_IGNOR_LIST', 'group_IDS_CHAT_GROUP_IGNOR_LIST', 'group_IDS_CHAT_GROUP_IGNORED',
         'group_IDS_CHAT_GROUP_BLACKLIST', 'group_IDS_CHAT_GROUP_BLACK_LIST', 'group_IDS_CHAT_GROUP_IGNORE']

try:
    import events, utils, callbacks
except:
    pass

import time

try:
    import xml
    os = xml.sax.saxutils.os
except:
    os = None


def _try(fn, default=None):
    try:
        return fn()
    except:
        return default


def _log(text):
    _try(lambda: utils.logInfo('[%s] %s' % (MOD_NAME, text)))


def _imp(name):
    """The module `name` by the real __import__, the package walked down to it."""
    mods = os.sys.modules
    top = (mods.get('__builtin__') or mods.get('builtins')).__import__(name)
    for part in name.split('.')[1:]:
        top = getattr(top, part)
    return top


def _hub():
    storage = _imp('dh.DataHubStorage')
    cc = _imp('ModsShell.API_v_1_0.dataHub').ComponentClass
    hub = storage.getDataHub(storage.CLIENT_HUB)
    return cc, hub.collections[cc.contact]


def _is_text(x):
    # by the type's name: the sandbox may lack basestring and isinstance
    return _try(lambda: type(x).__name__ in ('str', 'unicode'), False)


def _people(cc, group):
    """[(account id, name)] of a group, each once, by id."""
    found = []
    for f in group:
        if cc.accountSimple not in f:
            continue
        a = f.accountSimple
        i = int(a.dbId)
        if i in [p[0] for p in found]:
            continue
        name = _try(lambda: f.accountName.name, '') or ''
        found.append((i, name if _is_text(name) else ''))
    found.sort()
    return found


def _listed(coll):
    """The names of the groups the collection lists, by whichever way it answers to."""
    for attr in ('children', 'childs', '_children', 'groups', 'getChildren', 'keys'):
        v = _try(lambda: getattr(coll, attr))
        if v is None:
            continue
        called = _try(lambda: v())
        if called is not None:
            v = called
        if _try(lambda: v.keys) is not None:
            v = _try(lambda: list(v.keys()), [])
        names = []
        for c in _try(lambda: list(v), []):
            n = c if _is_text(c) else (_try(lambda: c.name) or _try(lambda: c.id))
            if n and _is_text(n) and n not in names:
                names.append(n)
        if names:
            return names
    return []


def contacts():
    """(friends, [(group name, [(id, name)])]): the friends group as StreamerMode reads it, then every other group
    found; None before the contacts have loaded (the login screen), nothing else walked then."""
    cc, coll = _hub()
    friends = coll.child(FRIENDS)
    if friends is None:
        return None
    groups = []
    for key in BLACK + [n for n in _listed(coll) if n != FRIENDS]:
        if key in [g[0] for g in groups]:
            continue
        g = _try(lambda: coll.child(key))
        if g is not None:
            groups.append((key, _try(lambda: _people(cc, g), [])))
    return _people(cc, friends), groups


def _text(s):
    if type(s).__name__ == 'unicode':
        s = s.encode('utf-8')
    out = ''
    for ch in str(s):
        if ch in '\\"':
            out += '\\' + ch
        elif ch < ' ':
            out += ' '
        else:
            out += ch
    return '"' + out + '"'


def _json(friends, groups, how, error):
    """`friends` stays a list of ids, as 主播模式 reads it; the names and groups beside it."""
    def people(ps):
        return '[' + ', '.join('[%d, %s]' % (i, _text(n)) for i, n in ps) + ']'
    gs = ', '.join('{"key": %s, "people": %s}' % (_text(k), people(ps)) for k, ps in groups)
    return '{"time": %d, "friends": [%s], "names": %s, "groups": [%s], "how": %s, "error": %s}' % (
        int(time.time()), ', '.join(str(i) for i, _ in friends), people(friends), gs, _text(how), _text(error))


def _write(text):
    """friends.json beside this file, swapped in whole where `os` allows it."""
    base = utils.getModDir()
    path = base + '/friends.json'
    if os is None:
        f = open(path, 'w')
        f.write(text)
        f.close()
        return
    tmp = path + '.tmp'
    f = open(tmp, 'w')
    f.write(text)
    f.close()
    if os.path.exists(path):
        os.remove(path)
    os.rename(tmp, path)


class Friends(object):
    def __init__(self):
        self.last = None
        self.error = ''
        _try(lambda: callbacks.callback(1.0, self.poll))
        _log('loaded')

    def poll(self):
        if not self.look():
            _try(lambda: callbacks.callback(POLL, self.poll))

    def look(self):
        """True once written: nothing more to do in this run of the game."""
        error = ''
        got = None
        try:
            got = contacts()
        except Exception as e:
            error = 'hub: %r' % (e,)
        if got is None:
            # before the contacts have loaded, or the hub out of reach: say so once
            if error and error != self.error:
                self.error = error
                _try(lambda: _write(_json([], [], 'none', error)))
                _log(error)
            return False
        if got != self.last:
            self.last = got
            return False
        try:
            _write(_json(got[0], got[1], 'hub', ''))
            _log('%d friends, %d groups written; done' % (len(got[0]), len(got[1])))
        except Exception as e:
            _log('write failed: %r' % (e,))
        return True


g_friends = Friends()
