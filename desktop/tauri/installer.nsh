; FFmpeg and FFprobe share libraries, but their executables are over 100 MiB apart
; in the solid archive. Keep enough history for NSIS to reuse the matching bytes.
SetCompressorDictSize 128
