#!/usr/bin/env bash
# Starts a Stalwart mail server in Docker, set up for the integration tests:
# plain IMAP and SMTP submission on the GreenMail test ports, the domain
# example.org and the tests' users, each with the password "secret".
#
#   scripts/stalwart-test-server.sh        then
#   MAIL_TEST_DOMAIN=example.org MAIL_TEST_FULL_LOGIN=1 \
#     cargo test -p mail-core --test greenmail -- --ignored
#
# For tests only: logins without TLS and weak passwords are allowed.
# Environment: NAME (container, default pn-stalwart), IMAGE, IMAP_PORT (3143),
# SMTP_PORT (3025), HTTP_PORT (18080, address books, calendars and
# administration), SIEVE_PORT (34190, ManageSieve), USERS (space-separated,
# default the tests' users), PASSWORD (secret) and DOMAIN (example.org).
set -euo pipefail

name=${NAME:-pn-stalwart}
image=${IMAGE:-stalwartlabs/stalwart:v1}
imap_port=${IMAP_PORT:-3143}
smtp_port=${SMTP_PORT:-3025}
http_port=${HTTP_PORT:-18080}
sieve_port=${SIEVE_PORT:-34190}
admin=admin:test-admin-password
read -ra users <<<"${USERS:-me add idle drafts outbox offline search invite older unicode attach others online replies folders blocking sieve rules queued bridge}"
password=${PASSWORD:-secret}
domain_name=${DOMAIN:-example.org}

# Settings live in Stalwart's data store; the config file only names it.
etc=$(mktemp -d)
echo '{"@type":"RocksDb","path":"/var/lib/stalwart/"}' >"$etc/config.json"
chmod -R a+rX "$etc"

docker rm -f "$name" >/dev/null 2>&1 || true
docker run -d --name "$name" \
  -e STALWART_RECOVERY_ADMIN="$admin" \
  -e STALWART_PUBLIC_URL="http://127.0.0.1:$http_port" \
  -v "$etc:/etc/stalwart" \
  -p "$imap_port:143" -p "$smtp_port:587" -p "$http_port:8080" -p "$sieve_port:4190" \
  "$image" >/dev/null

wait_ready() {
  for _ in $(seq 60); do
    curl -sf -o /dev/null -u "$admin" "http://127.0.0.1:$http_port/jmap/session" && return 0
    sleep 1
  done
  echo "Stalwart did not start" >&2
  docker logs "$name" >&2
  exit 1
}

# Posts method calls to Stalwart's administration API (which is JMAP) as the
# administrator; fails on any error.
jmap() {
  local response
  response=$(curl -sf -u "$admin" -H 'Content-Type: application/json' \
    "http://127.0.0.1:$http_port/jmap/" \
    -d "{\"using\":[\"urn:ietf:params:jmap:core\",\"urn:stalwart:jmap\"],\"methodCalls\":$1}")
  if grep -qE '"(notCreated|notUpdated|notDestroyed)"|"error"' <<<"$response"; then
    echo "Stalwart refused a setting: $response" >&2
    exit 1
  fi
  echo "$response"
}

wait_ready
account=$(curl -sf -u "$admin" "http://127.0.0.1:$http_port/jmap/session" |
  grep -o '"primaryAccounts":{"[^"]*":"[^"]*"' | grep -o '"[^"]*"$' | tr -d '"')

listener() {
  echo "{\"name\":\"$1\",\"bind\":{\"[::]:$2\":true},\"protocol\":\"$3\",\"useTls\":false,\"implicitTls\":false}"
}

# Server settings first: they take effect after a restart.
jmap "[
  [\"x:Authentication/set\", {\"accountId\":\"$account\", \"update\":{\"singleton\":
    {\"minPasswordLength\":1, \"minPasswordStrength\":\"zero\"}}}, \"0\"],
  [\"x:Imap/set\", {\"accountId\":\"$account\", \"update\":{\"singleton\":
    {\"allowPlainTextAuth\":true}}}, \"1\"],
  [\"x:MtaStageAuth/set\", {\"accountId\":\"$account\", \"update\":{\"singleton\":
    {\"saslMechanisms\":{\"match\":{\"0\":{\"if\":\"local_port != 25\",\"then\":\"[plain, login]\"}},\"else\":\"false\"}}}}, \"2\"],
  [\"x:NetworkListener/set\", {\"accountId\":\"$account\", \"create\":{
    \"imap\":$(listener imap 143 imap),
    \"submission\":$(listener submission 587 smtp)}}, \"3\"],
  [\"x:Domain/set\", {\"accountId\":\"$account\", \"create\":{\"d\":{\"name\":\"$domain_name\"}}}, \"4\"]
]" >/dev/null

# The tests send hundreds of messages from one address within seconds, and
# make many HTTP requests; the default rate limits would refuse them.
jmap "[[\"x:Http/set\", {\"accountId\":\"$account\", \"update\":{\"singleton\":
  {\"rateLimitAuthenticated\":null, \"rateLimitAnonymous\":null}}}, \"0\"]]" >/dev/null

throttles=$(jmap "[[\"x:MtaInboundThrottle/query\", {\"accountId\":\"$account\"}, \"0\"]]" |
  grep -o '"ids":\[[^]]*\]' | grep -o '"[a-z0-9]*"' | grep -v '"ids"' | tr -d '"')
update=""
for id in $throttles; do update+="\"$id\":{\"enable\":false},"; done
if [[ -n $update ]]; then
  jmap "[[\"x:MtaInboundThrottle/set\", {\"accountId\":\"$account\", \"update\":{${update%,}}}, \"0\"]]" >/dev/null
fi

docker restart "$name" >/dev/null
wait_ready

domain=$(jmap "[[\"x:Domain/query\", {\"accountId\":\"$account\"}, \"0\"]]" |
  grep -o '"ids":\["[^"]*"' | grep -o '"[^"]*"$' | tr -d '"')
create=""
for user in "${users[@]}"; do
  create+="\"$user\":{\"@type\":\"User\",\"name\":\"$user\",\"domainId\":\"$domain\",
    \"credentials\":{\"0\":{\"@type\":\"Password\",\"secret\":\"$password\"}}},"
done
jmap "[[\"x:Account/set\", {\"accountId\":\"$account\", \"create\":{${create%,}}}, \"0\"]]" >/dev/null

# The IMAP and submission listeners answer once the server is back.
for _ in $(seq 30); do
  (exec 3<>"/dev/tcp/127.0.0.1/$imap_port") 2>/dev/null &&
    (exec 3<>"/dev/tcp/127.0.0.1/$smtp_port") 2>/dev/null && break
  sleep 1
done
echo "Stalwart is ready: IMAP on $imap_port, SMTP submission on $smtp_port, ManageSieve on $sieve_port, address books and calendars on http://127.0.0.1:$http_port"
