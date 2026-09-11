FROM alpine:3.22
RUN apk add --no-cache openssh \
    && adduser -D fixture \
    && echo 'fixture:test-only' | chpasswd \
    && mkdir -p /home/fixture/Desktop /run/sshd \
    && chown -R fixture:fixture /home/fixture
RUN printf '\nPasswordAuthentication yes\nPermitRootLogin no\nAllowUsers fixture\n' >> /etc/ssh/sshd_config
EXPOSE 22
CMD ["sh", "-c", "ssh-keygen -A && exec /usr/sbin/sshd -D -e"]
