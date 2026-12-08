#!/usr/bin/env bash
# Re-run the per-stage speed experiments reported in bench/results/stage-experiments.json.
# Everything runs one after another: the stages are CPU-bound and must not overlap.
#
#   BENCH_CACHE=/path/to/cache [MODEL=ggml-small.bin] [QUIET_LOAD=1.5] [RESULTS=file.json] \
#       bash bench/run_stage_experiments.sh asr-models|asr-variants|asr-full|render
#
# Needs: $BENCH_CACHE/whisper/{src/build/bin/whisper-cli,models/*.bin}, $BENCH_CACHE/video/voa-aukus-2021.mp4,
# and for "render" a subtitles.ass in $BENCH_CACHE/work/render/ (see bench/README.md).
set -euo pipefail
cd "$(dirname "$0")/.."
W=${BENCH_CACHE:?set BENCH_CACHE}
BIN=$W/whisper/src/build/bin/whisper-cli
M=$W/whisper/models
MODEL=${MODEL:-ggml-small.bin}
VAD=$M/ggml-silero-v5.1.2.bin
R="--results ${RESULTS:-bench/results/stage-experiments.json}"
SB="python3 bench/stage_bench.py $R ${QUIET_LOAD:+--quiet-load $QUIET_LOAD}"   # QUIET_LOAD=1.5 waits for an idle machine
mkdir -p "$W/work/asr" "$W/work/render"
[ -f "$W/work/voa.wav" ] || $SB extract --video "$W/video/voa-aukus-2021.mp4" --output "$W/work/voa.wav"
[ -f "$W/work/voa-120s.wav" ] || ffmpeg -nostdin -hide_banner -loglevel error -y -ss 60 -t 120 -i "$W/work/voa.wav" -c:a pcm_s16le "$W/work/voa-120s.wav"
tag=${MODEL#ggml-}; tag=${tag%.bin}

case "${1:?asr-models|asr-variants|asr-full|render}" in
asr-models)   # each model with the app's arguments, 120 s excerpt
  for m in base small large-v3-turbo-q5_0 large-v3-turbo; do
    $SB asr --whisper "$BIN" --model "$M/ggml-$m.bin" --wav "$W/work/voa-120s.wav" --label "x120-$m-default" --out "$W/work/asr"
  done ;;
asr-variants) # one model, 120 s excerpt, one change at a time
  A="--whisper $BIN --model $M/$MODEL --wav $W/work/voa-120s.wav --out $W/work/asr"
  $SB asr $A --label "x120-$tag-t4-again"
  $SB asr $A --label "x120-$tag-t2" --threads 2
  $SB asr $A --label "x120-$tag-t1" --threads 1
  $SB asr $A --label "x120-$tag-t8" --threads 8
  $SB asr $A --label "x120-$tag-beam1" --beam 1
  $SB asr $A --label "x120-$tag-vad" --vad "$VAD"
  $SB asr $A --label "x120-$tag-p2t2" --processors 2 --threads 2
  $SB asr-split $A --label "x120-$tag-split2x2" --parts 2 --threads-each 2
  $SB asr-split $A --label "x120-$tag-split4x1" --parts 4 --threads-each 1
  $SB asr-split $A --label "x120-$tag-split4x1-beam1" --parts 4 --threads-each 1 --beam 1
  for v in t2 t1 t8 beam1 vad p2t2 split2x2 split4x1 split4x1-beam1; do
    $SB cer --reference "$W/work/asr/x120-$tag-t4-again.srt" --hypothesis "$W/work/asr/x120-$tag-$v.srt" --label "cer-x120-$tag-$v-vs-t4"
  done ;;
asr-full)     # whole 496 s file: current behaviour against the best variants
  A="--whisper $BIN --model $M/$MODEL --wav $W/work/voa.wav --out $W/work/asr"
  $SB asr $A --label "full-$tag-default"
  $SB asr-split $A --label "full-$tag-split4x1" --parts 4 --threads-each 1
  $SB asr $A --label "full-$tag-vad" --vad "$VAD"
  $SB asr $A --label "full-$tag-beam1" --beam 1
  for v in split4x1 vad beam1; do
    $SB cer --reference "$W/work/asr/full-$tag-default.srt" --hypothesis "$W/work/asr/full-$tag-$v.srt" --label "cer-full-$tag-$v-vs-default"
  done ;;
render)       # libx264 settings against a lossless render of the same filter chain
  V=$W/video/voa-aukus-2021.mp4; D=$W/work/render; ASS=$D/subtitles.ass
  # The exact ASS the app burns in: BINARY=opencreator CAPTIONS=bilingual.srt (kept by run_pipeline.py --keep)
  [ -f "$ASS" ] || python3 bench/stage_bench.py grab-ass --binary "${BINARY:?}" --video "$V" --captions "${CAPTIONS:?}" --output "$ASS"
  $SB render --video "$V" --ass "$ASS" --output "$D/lossless.mp4" --label render-lossless-reference --preset ultrafast --crf 0
  $SB render --video "$V" --ass "$ASS" --output "$D/veryfast22.mp4" --label render-current-veryfast-crf22
  $SB render --video "$V" --ass "$ASS" --output "$D/superfast22.mp4" --label render-superfast-crf22 --preset superfast
  $SB render --video "$V" --ass "$ASS" --output "$D/ultrafast22.mp4" --label render-ultrafast-crf22 --preset ultrafast
  $SB render --video "$V" --ass "$ASS" --output "$D/ultrafast20.mp4" --label render-ultrafast-crf20 --preset ultrafast --crf 20
  $SB render --video "$V" --ass "$ASS" --output "$D/veryfast22-copyaudio.mp4" --label render-veryfast-crf22-copy-audio --copy-audio
  $SB render --video "$V" --ass "$ASS" --output "$D/faster22.mp4" --label render-faster-crf22 --preset faster
  for v in veryfast22 superfast22 ultrafast22 ultrafast20 faster22; do
    $SB quality --candidate "$D/$v.mp4" --reference "$D/lossless.mp4" --label "quality-$v-vs-lossless"
  done ;;
esac
