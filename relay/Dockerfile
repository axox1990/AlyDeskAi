# AlyDeskAi relay: dependency-free Python 3.12 stdlib only.
FROM python:3.12-slim

RUN useradd --system --home /data --shell /usr/sbin/nologin relay \
    && mkdir -p /data && chown relay:relay /data

WORKDIR /app
COPY relay.py /app/relay.py

ENV ALYDESKAI_RELAY_HOST=0.0.0.0 \
    ALYDESKAI_RELAY_PORT=8080 \
    ALYDESKAI_RELAY_STATE_FILE=/data/relay-state.json \
    ALYDESKAI_RELAY_AUDIT_FILE=/data/relay-audit.jsonl

# State (hashed tokens/devices) must survive restarts: mount a volume here.
VOLUME ["/data"]
EXPOSE 8080
USER relay

HEALTHCHECK --interval=30s --timeout=5s --retries=3 \
  CMD python3 -c "import urllib.request; urllib.request.urlopen('http://127.0.0.1:8080/healthz', timeout=4)"

# Terminate TLS in a reverse proxy in front of this container; set
# ALYDESKAI_RELAY_PUBLIC_URL and ALYDESKAI_RELAY_OWNER_PASSWORD_HASH.
CMD ["python3", "/app/relay.py", "serve"]
