#!/bin/sh
# usage: harness.sh <name> <binary>; one time-boxed restore run against a COPY of prod session data.
NAME=$1; BIN=$2; SECS=${RUN_SECS:-900}
R=/run/$NAME; mkdir -p $R/db $R/cache
cp -a /m/db/. $R/db/; cp -a /m/cache/. $R/cache/
up() { cut -d' ' -f1 /proc/uptime; }
T0=$(up); LOG=$R/rtbit.log; RES=/out/result-$NAME.tsv
echo "name=$NAME bin=$BIN secs=$SECS torrents_on_disk=$(ls $R/db/com.rtbit.session/*.torrent | wc -l)" | tee $RES
RTBIT_FASTRESUME=true RTBIT_IPV4_ONLY=true RTBIT_DOWNLOAD_FOLDER=/rtbit_downloads RTBIT_COMPLETED_FOLDER=/rtbit_completed \
RTBIT_STORAGE_READ_ONLY=${RO:-true} RTBIT_DHT_DISABLE=true RTBIT_TCP_LISTEN_DISABLE=true RTBIT_UPNP_PORT_FORWARD_DISABLE=true RTBIT_LSD_DISABLE=true \
RTBIT_HTTP_API_LISTEN_ADDR=127.0.0.1:3030 HOME=$R \
nice -n 19 $(command -v ionice >/dev/null && echo ionice -c3) $BIN server start --persistence-location $R/db/com.rtbit.session > $LOG 2>&1 &
PID=$!
printf 't_s\tapi\ttorrents_listed\tadded_log\tchecked_log\tread_MB\n' | tee -a $RES
API=""; 
while :; do
  NOW=$(up); EL=$(echo "$NOW $T0" | awk '{printf "%.1f",$1-$2}')
  kill -0 $PID 2>/dev/null || { echo "process exited at ${EL}s" | tee -a $RES; break; }
  H=$(wget -q -T2 -O- http://127.0.0.1:3030/healthz 2>/dev/null | head -c 40)
  if [ -n "$H" ] && [ -z "$API" ]; then API=$EL; echo "API_READY_S=$API" | tee -a $RES; fi
  N=$( [ -n "$API" ] && wget -q -T3 -O- http://127.0.0.1:3030/torrents 2>/dev/null | grep -o '"info_hash"' | wc -l || echo -)
  A=$(grep -c "added torrent" $LOG); C=$(grep -c "Initial check results" $LOG)
  RB=$(awk '/^read_bytes/{printf "%d",$2/1048576}' /proc/$PID/io 2>/dev/null)
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$EL" "${API:+up}" "$N" "$A" "$C" "$RB" | tee -a $RES
  awk -v e=$EL -v s=$SECS 'BEGIN{exit !(e>=s)}' && { echo "timebox reached at ${EL}s" | tee -a $RES; break; }
  sleep 15
done
kill -TERM $PID 2>/dev/null; sleep 5; kill -KILL $PID 2>/dev/null
cp $LOG /out/log-$NAME.txt 2>/dev/null; grep -i -E "error|panic|fail|unexpected|usage" $LOG | head -8 | cut -c1-220 | tee -a $RES; echo "log lines: $(wc -l < $LOG)" | tee -a $RES
