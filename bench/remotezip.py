"""Read single members of a huge remote .zip through HTTP Range requests.

Only the central directory and the requested members are downloaded, so a few
subtitle files can be pulled out of OPUS archives that are 1-14 GB each.
"""

import io
import urllib.request
import zipfile

BLOCK = 4 * 1024 * 1024


class HttpRangeFile(io.RawIOBase):
    def __init__(self, url, timeout=120):
        self.url = url
        self.timeout = timeout
        self.pos = 0
        self.blocks = {}
        self.fetched_bytes = 0
        request = urllib.request.Request(url, method="HEAD")
        with urllib.request.urlopen(request, timeout=timeout) as response:
            self.size = int(response.headers["Content-Length"])

    def seekable(self):
        return True

    def readable(self):
        return True

    def tell(self):
        return self.pos

    def seek(self, offset, whence=io.SEEK_SET):
        base = {io.SEEK_SET: 0, io.SEEK_CUR: self.pos, io.SEEK_END: self.size}[whence]
        self.pos = base + offset
        return self.pos

    def _block(self, index):
        if index not in self.blocks:
            start = index * BLOCK
            end = min(start + BLOCK, self.size) - 1
            request = urllib.request.Request(self.url, headers={"Range": f"bytes={start}-{end}"})
            last_error = None
            for _ in range(4):
                try:
                    with urllib.request.urlopen(request, timeout=self.timeout) as response:
                        if response.status != 206:
                            raise OSError(f"server ignored Range request: HTTP {response.status}")
                        data = response.read()
                    if len(data) != end - start + 1:
                        raise OSError("short range response")
                    break
                except OSError as error:
                    last_error = error
            else:
                raise last_error
            self.fetched_bytes += len(data)
            if len(self.blocks) > 48:
                self.blocks.pop(next(iter(self.blocks)))
            self.blocks[index] = data
        return self.blocks[index]

    def read(self, size=-1):
        if size < 0:
            size = self.size - self.pos
        size = max(0, min(size, self.size - self.pos))
        out = bytearray()
        while len(out) < size:
            index, offset = divmod(self.pos, BLOCK)
            chunk = self._block(index)[offset : offset + size - len(out)]
            out += chunk
            self.pos += len(chunk)
        return bytes(out)

    def readinto(self, buffer):
        data = self.read(len(buffer))
        buffer[: len(data)] = data
        return len(data)


def open_remote_zip(url):
    """Return (ZipFile, HttpRangeFile) for a remote archive."""
    raw = HttpRangeFile(url)
    return zipfile.ZipFile(io.BufferedReader(raw, buffer_size=BLOCK)), raw
