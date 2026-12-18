#!/usr/bin/env bash
# Banco de red: emite con el selftest contra un servidor RTMP local (ffmpeg)
# a través de una red simulada (tc netem) y mide cómo responde el bitrate
# dinámico. Todo corre en un espacio de red aislado (unshare -r -n): no hace
# falta sudo y no toca la conexión real del equipo.
#
# Uso: scripts/bench-network.sh [escenario...]
#   Escenarios: limpio kick kick-bbr atascos corta (por defecto, todos).
#   SECS=150         duración de cada escenario
#   BIN=…            binario (por defecto target/release/midulive)
#   VIDEO=…          vídeo con movimiento que llena el lienzo (si falta, se genera)
#   OUT=…            carpeta de resultados (por defecto target/bench-red/AAAAMMDD-HHMMSS)
#
# Limitaciones: las pérdidas de netem son al azar, no a ráfagas como en una
# red real; el servidor es ffmpeg, no Kick (no reproduce su búfer de ingesta).
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SECS=${SECS:-150}
BIN=${BIN:-$ROOT/target/release/midulive}
OUT=${OUT:-$ROOT/target/bench-red/$(date +%Y%m%d-%H%M%S)}
VIDEO=${VIDEO:-$ROOT/target/bench-red/movimiento.mp4}
TARGET_KBPS=6000 # el selftest con --1080p60
ALL=(limpio kick kick-bbr atascos corta)

if [[ -z "${BENCH_INSIDE:-}" ]]; then
    command -v ffmpeg >/dev/null || { echo "Falta ffmpeg" >&2; exit 1; }
    [[ -x "$BIN" ]] || { echo "Falta $BIN (cargo build --release)" >&2; exit 1; }
    mkdir -p "$OUT" "$(dirname "$VIDEO")"
    if [[ ! -f "$VIDEO" ]]; then
        echo "Generando vídeo de prueba con movimiento…"
        nice -n 19 ffmpeg -hide_banner -loglevel error -y \
            -f lavfi -i "testsrc2=size=1920x1080:rate=60,noise=alls=12:allf=t" -t 20 \
            -c:v libx264 -preset veryfast -b:v 20M -maxrate 20M -bufsize 20M -pix_fmt yuv420p -an "$VIDEO"
    fi
    exec unshare -r -n env BENCH_INSIDE=1 SECS="$SECS" BIN="$BIN" OUT="$OUT" VIDEO="$VIDEO" "$0" "$@"
fi

ip link set lo up

# Red: retardo de ida (la vuelta lleva el mismo), pérdidas y techo de subida
# sólo en el sentido de los datos (puerto de destino 1935); las confirmaciones
# vuelven sin pérdidas. RTT = 2 × retardo.
set_link() { # retardo_ms perdidas_% subida_mbit
    tc qdisc del dev lo root 2>/dev/null || true
    [[ "$1" == 0 && "$2" == 0 && "$3" == 0 ]] && return
    local rate=() loss=()
    [[ "$3" != 0 ]] && rate=(rate "${3}mbit")
    [[ "$2" != 0 ]] && loss=(loss "${2}%")
    tc qdisc add dev lo root handle 1: prio
    tc qdisc add dev lo parent 1:1 handle 10: netem delay "${1}ms" "${loss[@]}" "${rate[@]}" limit 100000
    tc qdisc add dev lo parent 1:2 handle 20: netem delay "${1}ms" limit 100000
    tc filter add dev lo parent 1: protocol ip u32 match ip dport 1935 0xffff flowid 1:1
    tc filter add dev lo parent 1: protocol ip u32 match ip sport 1935 0xffff flowid 1:2
}
# Atasco: la subida cae a 1 Mbit/s unos segundos (como los de Kick del 13-12).
jam() { # retardo perdidas subida segundos
    tc qdisc change dev lo parent 1:1 handle 10: netem delay "${1}ms" loss "${2}%" rate 1mbit limit 100000
    sleep "$4"
    tc qdisc change dev lo parent 1:1 handle 10: netem delay "${1}ms" loss "${2}%" rate "${3}mbit" limit 100000
}

run_scenario() {
    local name=$1 delay=0 loss=0 up=0 cc=cubic jams=0
    case "$name" in
        limpio) ;;
        kick) delay=75 loss=1.5 up=10 ;;
        kick-bbr) delay=75 loss=1.5 up=10 cc=bbr ;;
        atascos) delay=75 loss=1.5 up=10 cc=bbr jams=1 ;;
        corta) delay=30 up=4 ;;
        *) echo "Escenario desconocido: $name" >&2; return 1 ;;
    esac
    local dir=$OUT/$name
    mkdir -p "$dir/tmp" "$dir/cfg"
    sysctl -qw net.ipv4.tcp_congestion_control="$cc"
    set_link "$delay" "$loss" "$up"
    echo "== $name: RTT $((delay * 2)) ms, pérdidas $loss %, subida ${up} Mbit/s (0 = sin límite), $cc$([[ $jams == 1 ]] && echo ', atascos de 4 s cada 40 s')"

    ffmpeg -hide_banner -loglevel error -stats_period 1 -progress "$dir/receptor.txt" \
        -listen 1 -i rtmp://127.0.0.1:1935/live/selftest -c copy -f null - 2>"$dir/receptor.err" &
    local rx=$!
    sleep 1
    if [[ $jams == 1 ]]; then
        ( sleep 30; while true; do jam "$delay" "$loss" "$up" 4; echo "atasco $(date +%T)" >>"$dir/atascos.txt"; sleep 36; done ) &
    fi
    local jammer=$!
    TMPDIR=$dir/tmp MIDULIVE_CONFIG_DIR=$dir/cfg MIDULIVE_LOG_DIR=$dir \
        nice -n 19 "$BIN" --selftest rtmp://127.0.0.1:1935/live --1080p60 --video "$VIDEO" --video-full --secs "$SECS" \
        >"$dir/envio.txt" 2>"$dir/envio.err" || echo "  (el selftest salió con error, ver $dir/envio.err)"
    if [[ $jams == 1 ]]; then kill "$jammer" 2>/dev/null || true; fi
    kill "$rx" 2>/dev/null || true; wait "$rx" 2>/dev/null || true
    rm -rf "$dir/tmp"
    summarize "$name" "$dir" | tee -a "$OUT/resumen.txt"
}

# Por segundo: lo que sale hacia el destino (envio.txt) y las imágenes que
# llegan al servidor (receptor.txt). Se descartan los 10 primeros segundos.
summarize() {
    local name=$1 dir=$2
    awk -v name="$name" -v target="$TARGET_KBPS" '
        FILENAME ~ /envio.txt$/ && /destinos=/ {
            t = $1; sub(/^t=/, "", t); sub(/s$/, "", t); t += 0
            d = $0; sub(/.*destinos=\[\(/, "", d); split(d, f, ", ")
            kbps = f[2] + 0; drop = f[3] + 0; sub(/\).*/, "", drop)
            if (t > 10) { n++; sum += kbps; if (kbps < target / 2) low++; ks[n] = kbps }
            dropped = drop
            if ($0 ~ /fps=[1-9]/) frames_seen = 1
        }
        FILENAME ~ /receptor.txt$/ && /^frame=/ { split($0, g, "="); fr = g[2] + 0; sec++; if (sec > 10) { r++; got = fr - prev; if (got < 30) stall++ } prev = fr }
        FILENAME ~ /midulive.log$/ && /Bitrate dinámico:/ {
            line = $0; sub(/.*Bitrate dinámico: /, "", line); split(line, b, " ")
            if (b[3] + 0 < b[1] + 0) cuts++; else ups++
        }
        END {
            # p10 sin asort (mawk no lo tiene): inserción, son pocos segundos.
            for (i = 2; i <= n; i++) { v = ks[i]; j = i - 1; while (j > 0 && ks[j] > v) { ks[j + 1] = ks[j]; j-- } ks[j + 1] = v }
            p10 = n ? ks[int(n * 0.1) + 1] : 0
            if (!frames_seen) { printf "%-9s NO VÁLIDO: la fuente de vídeo no dio imágenes\n", name; exit }
            printf "%-9s envío medio %5d kbps · p10 %5d · s<50%% %3d/%d · descartadas %5d · recortes %2d subidas %2d · s a saltos en el servidor %3d/%d\n",
                name, n ? sum / n : 0, p10, low, n, dropped, cuts, ups, stall, r
        }' "$dir/envio.txt" "$dir/receptor.txt" "$dir/midulive.log" 2>/dev/null
}

scenarios=("$@")
[[ ${#scenarios[@]} == 0 ]] && scenarios=("${ALL[@]}")
echo "Resultados en $OUT"
for s in "${scenarios[@]}"; do run_scenario "$s"; done
