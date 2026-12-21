#!/bin/sh
# What the demo computer may reach: HTTPS and DNS on the internet, and the
# node's own published HTTPS port (push.codeg.app may resolve to this node).
# Nothing else: no cloud metadata (169.254.169.254), no private or Docker
# ranges, no other ports. Traffic to the node itself (its own addresses) is
# the host firewall's (ufw) to judge, as for anyone else.
#
# Docker passes everything it forwards through DOCKER-USER first and never
# touches that chain, so the rules live there, keyed on the egress network's
# bridge (named in docker-compose.yml). Idempotent; run as root on the node,
# at boot by codeg-demo-firewall.service.
#
# Two chains take turns: the new rules are built in the one nothing jumps
# to, switched on, and only then is the other one switched off, so a run
# that stops halfway leaves complete rules in place. Once the rules are
# checked, the run leaves $READY, which the container needs to start (see
# the entrypoint in docker-compose.yml); /run is empty after a reboot, so
# the demo stays down until this has run.
set -eu
BRIDGE=codeg-demo-eg
A=CODEG-DEMO-A
B=CODEG-DEMO-B
READY=/run/codeg-demo/firewall-ok

rm -f "$READY"
iptables -N DOCKER-USER 2>/dev/null || true
# Whether DOCKER-USER jumps to chain $1, as of the last listing. A listing
# that fails ends the run (set -e) rather than reading as "no jump".
list() { RULES=$(iptables -S DOCKER-USER); }
jumped() { printf '%s\n' "$RULES" | grep -q -- "-i $BRIDGE -j $1\$"; }
# Done only once a fresh listing shows no jump to it; a deletion that fails
# ends the run, before anything is flushed.
unjump() {
  list
  while jumped "$1"; do
    iptables -D DOCKER-USER -i "$BRIDGE" -j "$1"
    list
  done
}
list

# An earlier run stopped between switching on and off: both are complete,
# so either can go.
if jumped "$A" && jumped "$B"; then unjump "$B"; fi
if jumped "$A"; then NEW=$B OLD=$A; else NEW=$A OLD=$B; fi

iptables -N "$NEW" 2>/dev/null || iptables -F "$NEW"
iptables -A "$NEW" -m conntrack --ctstate ESTABLISHED,RELATED -j RETURN
# A published port of this node, reached by its public address (DNAT).
iptables -A "$NEW" -p tcp -m conntrack --ctstate DNAT --ctorigdstport 443 -j RETURN
for net in 0.0.0.0/8 10.0.0.0/8 100.64.0.0/10 127.0.0.0/8 169.254.0.0/16 \
  172.16.0.0/12 192.0.0.0/24 192.168.0.0/16 198.18.0.0/15 224.0.0.0/4 \
  240.0.0.0/4; do
  iptables -A "$NEW" -d "$net" -j DROP
done
iptables -A "$NEW" -p tcp --dport 443 -j RETURN
iptables -A "$NEW" -p udp --dport 53 -j RETURN
iptables -A "$NEW" -p tcp --dport 53 -j RETURN
iptables -A "$NEW" -j DROP

iptables -I DOCKER-USER 1 -i "$BRIDGE" -j "$NEW"
unjump "$OLD"
iptables -F "$OLD" 2>/dev/null || true
iptables -X "$OLD" 2>/dev/null || true

list
jumped "$NEW"
iptables -S "$NEW" | grep -q -- "-d 169.254.0.0/16 -j DROP"
mkdir -p "$(dirname "$READY")"
touch "$READY"
echo "firewall set ($NEW)"
