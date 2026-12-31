FROM alpine:3.25@sha256:deacde40308b959536d03736c06b3d40e090189155a25fe244ec5c606cf9dc2e
RUN apk add openssh curl
# root gets an empty password, which sshd refuses to accept for a login.
# `passwd -u` fails on current Alpine, where root is not locked to begin with.
RUN passwd -d root
ENTRYPOINT ["/usr/sbin/sshd", "-De"]
