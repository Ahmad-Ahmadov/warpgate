FROM mariadb:12.3.4@sha256:b34e1f2b9d369e43e98f3345357ad009bbbe05ccba97c83f1ee616b6f614d021

ENV MYSQL_DATABASE=db
ENV MYSQL_ROOT_PASSWORD=123

ADD init.sql /docker-entrypoint-initdb.d
