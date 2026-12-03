#!/bin/sh
set -eu
image=$1
docker run --rm --network none "$image" java -version
docker run --rm --network none "$image" mvn --version
docker run --rm --network none "$image" bash -euc '
  cd "$(mktemp -d)"
  printf "%s\n" "<project xmlns=\"http://maven.apache.org/POM/4.0.0\"><modelVersion>4.0.0</modelVersion><groupId>org.erp4us</groupId><artifactId>builder-smoke</artifactId><version>1</version><packaging>pom</packaging></project>" > pom.xml
  mvn --batch-mode --offline --no-transfer-progress validate
'
