"""codecs registry and standard encoding helpers for Zipp Python."""
import builtins
import _codecs

BOM_UTF8 = b"\xef\xbb\xbf"
BOM_UTF16_LE = BOM_LE = b"\xff\xfe"
BOM_UTF16_BE = BOM_BE = b"\xfe\xff"
BOM_UTF32_LE = b"\xff\xfe\x00\x00"
BOM_UTF32_BE = b"\x00\x00\xfe\xff"
BOM = BOM_UTF16 = BOM_UTF16_LE
BOM_UTF32 = BOM_UTF32_LE
BOM32_LE = BOM_UTF16_LE
BOM32_BE = BOM_UTF16_BE
BOM64_LE = BOM_UTF32_LE
BOM64_BE = BOM_UTF32_BE


# ---- error handlers

def strict_errors(exception):
    if isinstance(exception, BaseException):
        raise exception
    raise TypeError("codec must pass exception instance")


def ignore_errors(exception):
    return _span(exception), exception.end


def replace_errors(exception):
    _span(exception)
    if isinstance(exception, UnicodeEncodeError):
        return "?" * (exception.end - exception.start), exception.end
    if isinstance(exception, UnicodeDecodeError):
        return "\ufffd", exception.end
    return "\ufffd" * (exception.end - exception.start), exception.end


def xmlcharrefreplace_errors(exception):
    if not isinstance(exception, UnicodeEncodeError):
        _span(None if not isinstance(exception, UnicodeError) else exception, True)
    text = exception.object[exception.start:exception.end]
    return "".join("&#%d;" % ord(c) for c in text), exception.end


def backslashreplace_errors(exception):
    _span(exception)
    part = exception.object[exception.start:exception.end]
    if isinstance(exception, UnicodeDecodeError):
        return "".join("\\x%02x" % b for b in part), exception.end
    out = []
    for c in part:
        n = ord(c)
        out.append("\\x%02x" % n if n < 0x100 else "\\u%04x" % n if n < 0x10000 else "\\U%08x" % n)
    return "".join(out), exception.end


def _span(exception, refuse=False):
    if refuse or not isinstance(exception, (UnicodeEncodeError, UnicodeDecodeError, UnicodeTranslateError)):
        raise TypeError("don't know how to handle %s in error callback" % type(exception).__name__)
    return ""


def _recode_error(name):
    # surrogateescape and surrogatepass, asked of the codec itself.
    def handler(exception):
        if isinstance(exception, UnicodeEncodeError):
            part = exception.object[exception.start:exception.end]
            return part.encode(exception.encoding, name), exception.end
        if isinstance(exception, UnicodeDecodeError):
            part = exception.object[exception.start:exception.end]
            return part.decode(exception.encoding, name), exception.end
        _span(exception, True)
    handler.__name__ = name
    return handler


_error_handlers = {
    "strict": strict_errors, "ignore": ignore_errors, "replace": replace_errors,
    "xmlcharrefreplace": xmlcharrefreplace_errors, "backslashreplace": backslashreplace_errors,
    "surrogateescape": _recode_error("surrogateescape"), "surrogatepass": _recode_error("surrogatepass"),
}


def register_error(name, error_handler, /):
    if not isinstance(name, str):
        raise TypeError("register_error() argument 1 must be str, not " + type(name).__name__)
    if not callable(error_handler):
        raise TypeError("handler must be callable")
    _error_handlers[name] = error_handler
    _codecs.set_error_handler(name, error_handler)


def lookup_error(name, /):
    handler = _error_handlers.get(name)
    if handler is None:
        raise LookupError("unknown error handler name '%s'" % (name,))
    return handler


# ---- codecs

class Codec:
    def encode(self, input, errors="strict"):
        raise NotImplementedError

    def decode(self, input, errors="strict"):
        raise NotImplementedError


class IncrementalEncoder:
    def __init__(self, errors="strict"):
        self.errors = errors
        self.buffer = ""

    def encode(self, input, final=False):
        raise NotImplementedError

    def reset(self):
        pass

    def getstate(self):
        return 0

    def setstate(self, state):
        pass


class IncrementalDecoder:
    def __init__(self, errors="strict"):
        self.errors = errors

    def decode(self, input, final=False):
        raise NotImplementedError

    def reset(self):
        pass

    def getstate(self):
        return (b"", 0)

    def setstate(self, state):
        pass


class BufferedIncrementalDecoder(IncrementalDecoder):
    """Keeps the bytes a codec could not decode yet for the next call."""

    def __init__(self, errors="strict"):
        IncrementalDecoder.__init__(self, errors)
        self.buffer = b""

    def _buffer_decode(self, input, errors, final):
        raise NotImplementedError

    def decode(self, input, final=False):
        data = self.buffer + bytes(input)
        result, consumed = self._buffer_decode(data, self.errors, final)
        self.buffer = data[consumed:]
        return result

    def reset(self):
        self.buffer = b""

    def getstate(self):
        return (self.buffer, 0)

    def setstate(self, state):
        self.buffer = state[0]


class StreamWriter(Codec):
    def __init__(self, stream, errors="strict"):
        self.stream = stream
        self.errors = errors

    def write(self, object):
        data, consumed = self.encode(object, self.errors)
        self.stream.write(data)

    def writelines(self, list):
        self.write("".join(list))

    def reset(self):
        pass

    def seek(self, offset, whence=0):
        self.stream.seek(offset, whence)
        if whence == 0 and offset == 0:
            self.reset()

    def __getattr__(self, name):
        return getattr(self.stream, name)

    def __enter__(self):
        return self

    def __exit__(self, type, value, tb):
        self.stream.close()


class StreamReader(Codec):
    def __init__(self, stream, errors="strict"):
        self.stream = stream
        self.errors = errors
        self._text = ""
        self._decoder = None

    def _decode_more(self, data, final):
        if self._decoder is None:
            self._decoder = _IncrementalFrom(self.decode, self.errors)
        return self._decoder.decode(data, final)

    def read(self, size=-1, chars=-1, firstline=False):
        want = chars if chars is not None and chars >= 0 else size
        if want is None or want < 0:
            text = self._text + self._decode_more(self.stream.read(), True)
            self._text = ""
            return text
        while len(self._text) < want:
            data = self.stream.read(max(want, 72))
            self._text += self._decode_more(data, not data)
            if not data:
                break
        text, self._text = self._text[:want], self._text[want:]
        return text

    def readline(self, size=None, keepends=True):
        while True:
            lines = self._text.splitlines(True)
            # A line that ends the text may still continue ("\r" then "\n").
            if len(lines) > 1:
                break
            data = self.stream.read(72)
            self._text += self._decode_more(data, not data)
            if not data:
                lines = self._text.splitlines(True)
                break
        if not lines:
            return ""
        line = lines[0]
        self._text = self._text[len(line):]
        return line if keepends else line.splitlines(False)[0]

    def readlines(self, sizehint=None, keepends=True):
        return self.read().splitlines(keepends)

    def reset(self):
        self._text = ""
        self._decoder = None

    def seek(self, offset, whence=0):
        self.stream.seek(offset, whence)
        self.reset()

    def __next__(self):
        line = self.readline()
        if line:
            return line
        raise StopIteration

    def __iter__(self):
        return self

    def __getattr__(self, name):
        return getattr(self.stream, name)

    def __enter__(self):
        return self

    def __exit__(self, type, value, tb):
        self.stream.close()


class StreamReaderWriter:
    encoding = "unknown"

    def __init__(self, stream, Reader, Writer, errors="strict"):
        self.stream = stream
        self.reader = Reader(stream, errors)
        self.writer = Writer(stream, errors)
        self.errors = errors

    def read(self, size=-1):
        return self.reader.read(size)

    def readline(self, size=None, keepends=True):
        return self.reader.readline(size, keepends)

    def readlines(self, sizehint=None):
        return self.reader.readlines(sizehint)

    def write(self, data):
        return self.writer.write(data)

    def writelines(self, list):
        return self.writer.writelines(list)

    def reset(self):
        self.reader.reset()
        self.writer.reset()

    def seek(self, offset, whence=0):
        self.stream.seek(offset, whence)
        self.reader.reset()

    def __next__(self):
        return next(self.reader)

    def __iter__(self):
        return self

    def __getattr__(self, name):
        return getattr(self.stream, name)

    def __enter__(self):
        return self

    def __exit__(self, type, value, tb):
        self.stream.close()


class CodecInfo(tuple):
    def __new__(cls, encode, decode, streamreader=None, streamwriter=None, incrementalencoder=None, incrementaldecoder=None, name=None, *, _is_text_encoding=None):
        self = tuple.__new__(cls, (encode, decode, streamreader, streamwriter))
        self.name = name
        self.encode = encode
        self.decode = decode
        self.incrementalencoder = incrementalencoder
        self.incrementaldecoder = incrementaldecoder
        self.streamwriter = streamwriter
        self.streamreader = streamreader
        if _is_text_encoding is not None:
            self._is_text_encoding = _is_text_encoding
        return self

    def __repr__(self):
        return "<codecs.CodecInfo object for encoding %s at %#x>" % (self.name, id(self))


def _pending(name, data):
    """How many bytes at the end of `data` begin a character it does not finish."""
    n = len(data)
    if name in ("utf-8", "utf-8-sig"):
        for back in range(1, min(n, 3) + 1):
            b = data[n - back]
            if b >= 0xC0:
                size = 2 if b < 0xE0 else 3 if b < 0xF0 else 4 if b < 0xF5 else 1
                if back >= size:
                    return 0
                # A second byte that can never follow is an error now.
                try:
                    data[n - back:].decode("utf-8")
                except UnicodeDecodeError as e:
                    return back if e.reason == "unexpected end of data" else 0
            if b < 0x80:
                return 0
        return 0
    if name.startswith("utf-16"):
        odd = n % 2
        if n - odd >= 2:
            high = data[n - odd - 2] if name == "utf-16-be" else data[n - odd - 1]
            if 0xD8 <= high <= 0xDB:
                return odd + 2
        return odd
    if name.startswith("utf-32"):
        return n % 4
    return 0


_MARKS = {"utf-8-sig": BOM_UTF8, "utf-16": BOM_UTF16, "utf-32": BOM_UTF32}


class _TextDecoder(BufferedIncrementalDecoder):
    """One of the runtime's text encodings, a piece at a time."""
    encoding = "utf-8"

    def __init__(self, errors="strict"):
        BufferedIncrementalDecoder.__init__(self, errors)
        # The encoding after its mark: chosen by the mark itself.
        self.known = None if self.encoding in _MARKS else self.encoding

    def _buffer_decode(self, data, errors, final):
        if self.known is None:
            size = 3 if self.encoding == "utf-8-sig" else 2 if self.encoding == "utf-16" else 4
            if len(data) < size and not final:
                if self.encoding != "utf-8-sig" or BOM_UTF8.startswith(data):
                    return "", 0
            if self.encoding == "utf-8-sig":
                self.known = "utf-8"
                skip = 3 if data[:3] == BOM_UTF8 else 0
            else:
                big = data[:size] == (BOM_UTF16_BE if size == 2 else BOM_UTF32_BE)
                self.known = self.encoding + ("-be" if big else "-le")
                skip = size if big or data[:size] == _MARKS[self.encoding] else 0
            text, used = self._buffer_decode(data[skip:], errors, final)
            return text, used + skip
        end = len(data) if final else len(data) - _pending(self.known, data)
        return _codecs.decode_text(data[:end], self.known, errors), end

    def reset(self):
        BufferedIncrementalDecoder.reset(self)
        self.known = None if self.encoding in _MARKS else self.encoding


class _TextEncoder(IncrementalEncoder):
    encoding = "utf-8"

    def __init__(self, errors="strict"):
        IncrementalEncoder.__init__(self, errors)
        self.started = False

    def encode(self, input, final=False):
        name = self.encoding
        if self.started and name in _MARKS:
            name = "utf-8" if name == "utf-8-sig" else name + "-le"
        self.started = True
        return _codecs.encode_text(input, name, self.errors)

    def reset(self):
        self.started = False


class _IncrementalFrom(BufferedIncrementalDecoder):
    """A stream's decoder made from its codec's `decode` function."""

    def __init__(self, decode, errors):
        BufferedIncrementalDecoder.__init__(self, errors)
        name = getattr(decode, "encoding", None)
        self.inner = _text_codec(name).incrementaldecoder(errors) if name else None
        self.whole = decode

    def decode(self, input, final=False):
        if self.inner is not None:
            return self.inner.decode(input, final)
        self.buffer += input
        if not final:
            return ""
        data, self.buffer = self.buffer, b""
        return self.whole(data, self.errors)[0]


_made = {}


def _text_codec(name):
    info = _made.get(name)
    if info is not None:
        return info

    def encode(input, errors="strict"):
        return _codecs.encode_text(input, name, "strict" if errors is None else errors), len(input)

    def decode(input, errors="strict"):
        return _codecs.decode_text(input, name, "strict" if errors is None else errors), len(input)

    decode.encoding = name
    prefix = name.replace("-", "_")
    encode.__name__ = encode.__qualname__ = prefix + "_encode"
    decode.__name__ = decode.__qualname__ = prefix + "_decode"
    namespace = {"encode": staticmethod(encode), "decode": staticmethod(decode)}
    _made[name] = info = CodecInfo(
        encode, decode,
        type("StreamReader", (StreamReader,), dict(namespace)),
        type("StreamWriter", (StreamWriter,), dict(namespace)),
        type("IncrementalEncoder", (_TextEncoder,), {"encoding": name}),
        type("IncrementalDecoder", (_TextDecoder,), {"encoding": name}),
        name=name, _is_text_encoding=True)
    return info


# ---- codecs from bytes to bytes and from str to str

def _hex_encode(input, errors="strict"):
    return bytes(input).hex().encode("ascii"), len(input)


def _hex_decode(input, errors="strict"):
    import binascii
    return binascii.a2b_hex(input), len(input)


def _base64_encode(input, errors="strict"):
    import base64
    return base64.encodebytes(bytes(input)), len(input)


def _base64_decode(input, errors="strict"):
    import base64
    return base64.decodebytes(bytes(input)), len(input)


def _zlib_encode(input, errors="strict"):
    import zlib
    return zlib.compress(input), len(input)


def _zlib_decode(input, errors="strict"):
    import zlib
    return zlib.decompress(input), len(input)


def _rot13(input, errors="strict"):
    out = []
    for c in input:
        base = 65 if "A" <= c <= "Z" else 97 if "a" <= c <= "z" else 0
        out.append(chr((ord(c) - base + 13) % 26 + base) if base else c)
    return "".join(out), len(input)


_transforms = {"hex": (_hex_encode, _hex_decode), "base64": (_base64_encode, _base64_decode),
               "zlib": (_zlib_encode, _zlib_decode), "rot13": (_rot13, _rot13)}
_search_functions = []


def _search(encoding):
    name = encoding.lower().replace(" ", "_").replace("-", "_")
    for function in _search_functions:
        info = function(name)
        if info is None:
            continue
        if not isinstance(info, tuple) or len(info) != 4:
            raise TypeError("codec search functions must return 4-tuples")
        return info if isinstance(info, CodecInfo) else CodecInfo(*info)
    return None


def register(search_function, /):
    if not callable(search_function):
        raise TypeError("argument must be callable")
    _search_functions.append(search_function)
    _codecs.set_search(_search)


def unregister(search_function, /):
    if search_function in _search_functions:
        _search_functions.remove(search_function)


def lookup(encoding, /):
    if not isinstance(encoding, str):
        raise TypeError("lookup() argument must be str, not " + type(encoding).__name__)
    name = _codecs.name_of(encoding)
    if name in _transforms:
        info = _made.get(name)
        if info is None:
            encode, decode = _transforms[name]
            _made[name] = info = CodecInfo(encode, decode, name=name if name != "rot13" else "rot-13", _is_text_encoding=False)
        return info
    if name is not None and name not in ("bz2", "quopri", "uu"):
        return _text_codec(name)
    info = _search(encoding)
    if info is None:
        raise LookupError("unknown encoding: " + encoding)
    return info


def encode(obj, encoding="utf-8", errors="strict"):
    return lookup(encoding).encode(obj, errors)[0]


def decode(obj, encoding="utf-8", errors="strict"):
    return lookup(encoding).decode(obj, errors)[0]


def getencoder(encoding):
    return lookup(encoding).encode


def getdecoder(encoding):
    return lookup(encoding).decode


def getincrementalencoder(encoding):
    encoder = lookup(encoding).incrementalencoder
    if encoder is None:
        raise LookupError(encoding)
    return encoder


def getincrementaldecoder(encoding):
    decoder = lookup(encoding).incrementaldecoder
    if decoder is None:
        raise LookupError(encoding)
    return decoder


def getreader(encoding):
    return lookup(encoding).streamreader


def getwriter(encoding):
    return lookup(encoding).streamwriter


def iterencode(iterator, encoding, errors="strict", **kwargs):
    encoder = getincrementalencoder(encoding)(errors, **kwargs)
    for input in iterator:
        output = encoder.encode(input)
        if output:
            yield output
    output = encoder.encode("", True)
    if output:
        yield output


def iterdecode(iterator, encoding, errors="strict", **kwargs):
    decoder = getincrementaldecoder(encoding)(errors, **kwargs)
    for input in iterator:
        output = decoder.decode(input)
        if output:
            yield output
    output = decoder.decode(b"", True)
    if output:
        yield output


def open(filename, mode="r", encoding=None, errors="strict", buffering=-1):
    if encoding is not None and "b" not in mode:
        # Text is decoded and encoded, but its line ends are left alone.
        return builtins.open(filename, mode, buffering=buffering, encoding=encoding, errors=errors, newline="")
    return builtins.open(filename, mode, buffering=buffering)


def _pair(name):
    info = _text_codec(name)

    def decode(data, errors="strict", final=False):
        end = len(data) if final else len(data) - _pending(name, data)
        return _codecs.decode_text(data[:end], name, "strict" if errors is None else errors), end

    return info.encode, decode


utf_8_encode, utf_8_decode = _pair("utf-8")
utf_16_encode, utf_16_decode = _pair("utf-16")
utf_16_le_encode, utf_16_le_decode = _pair("utf-16-le")
utf_16_be_encode, utf_16_be_decode = _pair("utf-16-be")
utf_32_encode, utf_32_decode = _pair("utf-32")
latin_1_encode, latin_1_decode = _pair("iso8859-1")
ascii_encode, ascii_decode = _pair("ascii")
