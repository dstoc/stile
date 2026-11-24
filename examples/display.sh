#!/bin/sh
set -eu
case "$(hostname -s)" in
  ld)
    exec stile outputs configure --json - <<'EOF'
[
  {"name":"HDMI-A-1","transform":"180","position":[0,0]},
  {"name":"HDMI-A-2","transform":"normal","position":[0,2160],"mode":{"width":3840,"height":2160,"refresh_mhz":143856}}
]
EOF
    ;;
  sl4)
    exec stile output configure --json '{"name":"eDP-1","transform":"normal","scale":1.0,"position":[0,0]}'
    ;;
esac
