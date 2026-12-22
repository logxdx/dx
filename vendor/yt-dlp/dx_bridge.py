"""dx's bridge to yt-dlp's extractors, run inside dx's embedded RustPython.

dx calls `suitable(url)` and `extract(url, opts_json)`; both answer JSON text in dx's own shape:
  {"_type": "video", ...Media fields...} | {"_type": "playlist", ...} | {"_type": "url", "url": ...}
  | {"error": {"code": DX_CODE, "message": ...}}
yt-dlp's code is used unchanged. dx's rules are kept here: no geo-bypass (no faked X-Forwarded-For), no crawler
User-Agent, DRM-protected formats left out. Networking is yt-dlp's own (urllib over RustPython's rustls ssl).
"""
import itertools
import json
import re

from yt_dlp import YoutubeDL
from yt_dlp.extractor import gen_extractor_classes
from yt_dlp.networking.exceptions import HTTPError, TransportError
from yt_dlp.utils import DownloadError, ExtractorError, GeoRestrictedError, UnsupportedError, determine_ext

_IES = None
_YDL = {}
_CRAWLER = re.compile(r'bot\b|crawler|spider|facebookexternalhit|slurp|bingpreview|Googlebot|bingbot', re.I)
_BROWSER_UA = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36'
_PROTOCOLS = {'https': 'https', 'http': 'https', 'm3u8': 'm3u8', 'm3u8_native': 'm3u8', 'http_dash_segments': 'dash'}


def _ies():
    global _IES
    if _IES is None:
        _IES = [ie for ie in gen_extractor_classes() if ie.ie_key() != 'Generic']
    return _IES


def suitable(url):
    """The key of the first yt-dlp extractor (not the generic one) that takes `url`, or ''."""
    for ie in _ies():
        try:
            if ie.suitable(url) and ie.working():
                return ie.ie_key()
        except Exception:
            pass
    return ''


class _Quiet:
    """yt-dlp's messages are not printed: errors come back to dx as codes."""

    def debug(self, msg):
        pass

    def info(self, msg):
        pass

    def warning(self, msg):
        pass

    def error(self, msg):
        pass


class _Ydl(YoutubeDL):
    def urlopen(self, req):
        # dx's rules on every request an extractor makes.
        try:
            headers = req.headers
            for k in list(headers.keys()):
                if k.lower() == 'x-forwarded-for':
                    del headers[k]
            ua = headers.get('User-Agent')
            if ua and _CRAWLER.search(ua):
                headers['User-Agent'] = self.params.get('http_headers', {}).get('User-Agent') or _BROWSER_UA
        except Exception:
            pass
        return super().urlopen(req)


def _ydl(opts):
    key = json.dumps(opts, sort_keys=True)
    y = _YDL.get(key)
    if y is None:
        params = {
            'quiet': True, 'no_warnings': True, 'noprogress': True, 'skip_download': True, 'logger': _Quiet(),
            'geo_bypass': False, 'geo_bypass_country': None, 'geo_bypass_ip_block': None,
            'socket_timeout': opts.get('socket_timeout') or 30,
            'extract_flat': 'in_playlist', 'noplaylist': not opts.get('yes_playlist', False),
            'allow_unplayable_formats': False, 'check_formats': False,
        }
        if opts.get('cookiefile'):
            params['cookiefile'] = opts['cookiefile']
        if opts.get('proxy'):
            params['proxy'] = opts['proxy']
        if opts.get('username'):
            params['username'] = opts['username']
            params['password'] = opts.get('password')
        if opts.get('video_password'):
            params['videopassword'] = opts['video_password']
        headers = dict(opts.get('headers') or {})
        if headers:
            params['http_headers'] = {**YoutubeDL({'quiet': True}).params['http_headers'], **headers}
        y = _Ydl(params)
        _YDL[key] = y
    return y


def _num(v, cast=float):
    try:
        return None if v is None else cast(v)
    except (TypeError, ValueError):
        return None


def _clean(d):
    return {k: v for k, v in d.items() if v is not None and v != [] and v != {}}


def _formats(ydl, info):
    out, groups, drm = [], {}, False
    for f in info.get('formats') or ([info] if info.get('url') else []):
        if f.get('has_drm'):
            drm = True
            continue
        # Neither picture nor sound (storyboards, subtitle files listed as formats): nothing to download as media.
        if f.get('vcodec') == 'none' and f.get('acodec') == 'none':
            continue
        ext = f.get('ext') or determine_ext(f.get('url') or '', 'mp4')
        if ext in ('vtt', 'srt', 'ass', 'ttml', 'json', 'mhtml', 'jpg', 'png', 'webp'):
            continue
        proto = _PROTOCOLS.get(f.get('protocol') or ('m3u8' if '.m3u8' in (f.get('url') or '') else 'https'))
        url = f.get('url')
        if not proto or not url or f.get('hls_aes') or url.startswith(('rtmp', 'rtsp', 'mms')):
            continue
        headers = {k: str(v) for k, v in (f.get('http_headers') or {}).items()}
        try:
            cookie = ydl.cookiejar.get_cookie_header(f.get('manifest_url') or url)
            if cookie and not any(k.lower() == 'cookie' for k in headers):
                headers['Cookie'] = cookie
        except Exception:
            pass
        if proto in ('m3u8', 'dash'):
            # One manifest: dx expands its variants itself (and joins a video variant with its audio track).
            manifest = f.get('manifest_url') or url
            if proto == 'dash' and not f.get('manifest_url'):
                continue
            if manifest in groups:
                continue
            groups[manifest] = True
            out.append(_clean({
                'format_id': proto if proto == 'dash' else 'hls', 'url': manifest, 'ext': 'mp4', 'protocol': proto,
                'http_headers': headers or None, 'language': f.get('language'),
                'segment_query': f.get('extra_param_to_segment_url'), 'key_query': f.get('extra_param_to_key_url'),
            }))
            continue
        out.append(_clean({
            'format_id': str(f.get('format_id') or len(out)), 'url': url, 'ext': ext, 'protocol': 'https',
            'vcodec': f.get('vcodec'), 'acodec': f.get('acodec'),
            'width': _num(f.get('width'), int), 'height': _num(f.get('height'), int), 'fps': _num(f.get('fps')),
            'tbr': _num(f.get('tbr')), 'abr': _num(f.get('abr')), 'asr': _num(f.get('asr'), int),
            'filesize': _num(f.get('filesize'), int), 'filesize_approx': _num(f.get('filesize_approx'), int),
            'language': f.get('language'), 'format_note': f.get('format_note'), 'dynamic_range': f.get('dynamic_range'),
            'preference': _num(f.get('preference') if f.get('preference') is not None else f.get('quality'), int),
            'http_headers': headers or None,
        }))
    return out, drm


def _subs(d):
    out = {}
    for lang, items in (d or {}).items():
        lst = [_clean({'url': s.get('url'), 'ext': s.get('ext') or 'vtt', 'name': s.get('name')}) for s in items or [] if s.get('url')]
        if lst:
            out[lang] = lst
    return out


def _chapters(info):
    ch = info.get('chapters') or []
    out = []
    for i, c in enumerate(ch):
        start = _num(c.get('start_time'))
        if start is None:
            continue
        end = _num(c.get('end_time'))
        if end is None:
            end = _num(ch[i + 1].get('start_time')) if i + 1 < len(ch) else _num(info.get('duration'))
        if end is None:
            continue
        out.append({'start_time': start, 'end_time': end, 'title': c.get('title') or f'Chapter {i + 1}'})
    return out


def _video(ydl, info):
    formats, drm = _formats(ydl, info)
    if not formats:
        if drm:
            return {'error': {'code': 'DRM_PROTECTED', 'message': f'{info.get("extractor_key")}: this media is DRM-protected, which dx doesn\'t download'}}
        return {'error': {'code': 'FORMAT_UNAVAILABLE', 'message': f'{info.get("extractor_key")}: no format dx can download'}}
    thumbs = [_clean({'url': t.get('url'), 'width': _num(t.get('width'), int), 'height': _num(t.get('height'), int)})
              for t in info.get('thumbnails') or [] if t.get('url')]
    return _clean({
        '_type': 'video',
        'id': str(info.get('id') or ''), 'title': info.get('title') or info.get('id') or 'video',
        'extractor': (info.get('extractor') or info.get('extractor_key') or 'ytdlp').lower(),
        'webpage_url': info.get('webpage_url') or info.get('original_url') or '',
        'uploader': info.get('uploader'), 'uploader_id': _str(info.get('uploader_id')),
        'channel': info.get('channel'), 'channel_id': _str(info.get('channel_id')),
        'upload_date': info.get('upload_date'), 'timestamp': _num(info.get('timestamp'), int),
        'duration': _num(info.get('duration')), 'description': info.get('description'),
        'view_count': _num(info.get('view_count'), int), 'like_count': _num(info.get('like_count'), int),
        'thumbnail': info.get('thumbnail') or (thumbs[-1]['url'] if thumbs else None), 'thumbnails': thumbs,
        'is_live': bool(info.get('is_live')) if info.get('is_live') is not None else None,
        'age_limit': _num(info.get('age_limit'), int),
        'tags': [str(t) for t in info.get('tags') or []],
        'formats': formats, 'subtitles': _subs(info.get('subtitles')),
        'automatic_captions': _subs(info.get('automatic_captions')), 'chapters': _chapters(info),
        'http_headers': {k: str(v) for k, v in (info.get('http_headers') or {}).items()} or None,
    })


def _str(v):
    return None if v is None else str(v)


def _entry_url(e):
    return e.get('url') if e.get('_type') in ('url', 'url_transparent') else (e.get('webpage_url') or e.get('original_url') or e.get('url'))


# Playlist entries that are whole videos (formats, no link of their own): dx's entries are links, so each gets a token
# `ytdlp-entry:<n>:<playlist link>` and is kept here for the run; a token from another run reads the playlist again.
_ENTRIES = {}
ENTRY = 'ytdlp-entry:'


def _entry(ydl, token):
    if token in _ENTRIES:
        return _ENTRIES[token]
    n, _, pl = token[len(ENTRY):].partition(':')
    info = ydl.extract_info(pl, download=False, process=False, ie_key=suitable(pl))
    for i, e in enumerate((info or {}).get('entries') or []):
        if i == int(n):
            return e
    raise ExtractError('that playlist entry is gone', expected=True)


def _result(ydl, info, limit, link=''):
    t = info.get('_type') or 'video'
    if t in ('url', 'url_transparent'):
        return {'_type': 'url', 'url': info['url']}
    if t in ('playlist', 'multi_video'):
        entries = []
        for i, e in enumerate(itertools.islice(info.get('entries') or [], limit)):
            if not isinstance(e, dict):
                continue
            u = _entry_url(e)
            if not u and (e.get('formats') or e.get('manifest_url')):
                u = f'{ENTRY}{i}:{link}'
                _ENTRIES[u] = e
            if u:
                entries.append(_clean({'url': u, 'id': _str(e.get('id')), 'title': e.get('title'),
                                       'duration': _num(e.get('duration')), 'uploader': e.get('uploader')}))
        out = _clean({'_type': 'playlist', 'id': str(info.get('id') or ''), 'title': info.get('title') or str(info.get('id') or 'playlist'),
                      'extractor': (info.get('extractor') or info.get('extractor_key') or 'ytdlp').lower(),
                      'webpage_url': info.get('webpage_url') or '', 'uploader': info.get('uploader')})
        out['entries'] = entries
        return out
    return _video(ydl, info)


def _code(e):
    if isinstance(e, DownloadError) and getattr(e, 'exc_info', None) and e.exc_info[1] is not None:
        e = e.exc_info[1]
    msg = str(getattr(e, 'orig_msg', None) or e)
    low = msg.lower()
    cause = e if isinstance(e, (HTTPError, TransportError)) else getattr(e, 'cause', None)
    if isinstance(e, GeoRestrictedError) or 'not available in your country' in low or 'geo restrict' in low:
        return 'GEO_RESTRICTED', msg
    if isinstance(e, UnsupportedError):
        return 'UNSUPPORTED_URL', msg
    if 'drm' in low:
        return 'DRM_PROTECTED', msg
    if any(w in low for w in ('login', 'log in', 'sign in', 'cookies', 'registered users', 'account', 'subscri', 'premium', 'password')):
        return 'LOGIN_REQUIRED', msg
    if isinstance(cause, HTTPError):
        s = cause.status
        return ('NOT_FOUND' if s in (404, 410) else 'HTTP_FORBIDDEN' if s in (401, 403) else 'HTTP_STATUS'), msg
    if isinstance(cause, TransportError):
        return 'NETWORK', msg
    if 'live' in low and ('not live' in low or 'offline' in low or 'not currently live' in low):
        return 'VIDEO_UNAVAILABLE', msg
    return 'VIDEO_UNAVAILABLE' if isinstance(e, ExtractorError) and getattr(e, 'expected', False) else 'EXTRACTOR_FAILED', msg


def extract(url, opts_json):
    opts = json.loads(opts_json or '{}')
    try:
        if url.startswith(ENTRY):
            ydl = _ydl({k: v for k, v in opts.items() if k not in ('ie_key', 'limit')})
            out = _video(ydl, _entry(ydl, url))
            if not out.get('webpage_url'):
                out['webpage_url'] = url[len(ENTRY):].partition(':')[2]
            return json.dumps(out)
        key = opts.get('ie_key') or suitable(url)
        if not key:
            return json.dumps({'error': {'code': 'NO_EXTRACTOR', 'message': 'no yt-dlp extractor takes this link'}})
        ydl = _ydl({k: v for k, v in opts.items() if k not in ('ie_key', 'limit')})
        info = ydl.extract_info(url, download=False, process=False, ie_key=key)
        if info is None:
            return json.dumps({'error': {'code': 'EXTRACTOR_FAILED', 'message': 'the extractor returned nothing'}})
        out = _result(ydl, info, int(opts['limit']) if opts.get('limit') else None, url)
        if out.get('_type') == 'video' and not out.get('webpage_url'):
            out['webpage_url'] = url
        return json.dumps(out)
    except Exception as e:  # noqa: BLE001 (every failure becomes a dx error)
        code, msg = _code(e)
        msg = re.sub(r'^ERROR: ', '', msg)
        return json.dumps({'error': {'code': code, 'message': msg[:500]}})
