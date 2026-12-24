# Fixture image for tests/test_posix_docker_crash.py (#597): the real-Docker tier of the posix
# launch crash tests. Base pinned by digest (alpine:3.25.1, resolved 2026-12-24); git from Alpine's
# repository at build time; `claude` is an INERT script that never contacts a model.
FROM alpine@sha256:deacde40308b959536d03736c06b3d40e090189155a25fe244ec5c606cf9dc2e
RUN apk add --no-cache git
COPY claude /usr/local/bin/claude
RUN chmod 0755 /usr/local/bin/claude
