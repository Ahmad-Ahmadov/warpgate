FROM mysql:9.7.4@sha256:5f4a2cb7e07ec00c119d129fea05b4f6013017ff1967eec9754c33dbb076be96

ENV MYSQL_DATABASE=db
ENV MYSQL_ROOT_PASSWORD=123

ADD init.sql /docker-entrypoint-initdb.d
