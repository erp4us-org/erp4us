FROM registry.access.redhat.com/ubi9/ubi@sha256:6636b79fba9e5044360366f189333c30b5ce528efd92c40c68b074592b971fcd
SHELL ["/bin/bash", "-e", "-u", "-o", "pipefail", "-c"]
RUN dnf install -y git-core tar gzip unzip findutils libicu \
    && dnf clean all

RUN case "$(uname -m)" in \
        x86_64) arch=x64; jdk_sha=bb8a93f9ae6e7a693b2b721e85dbeff26ae1a77447985a8d7afcdd9c7cf6222e ;; \
        aarch64) arch=aarch64; jdk_sha=8c72816a6b308842d5ed1f13e5826b69c567da4784f7238d7e800efa71fe54b1 ;; \
        ppc64le) arch=ppc64le; jdk_sha=4d3d75690785cf593002446005427bb3c61de163f2469343572cdcb0d258ed62 ;; \
        s390x) arch=s390x; jdk_sha=cb4cc8f52538c9a0e2bccdab5ea5e7cb1b14c1731e752f1f764ccc376fcb2225 ;; \
        *) echo 'No verified build JDK for this architecture' >&2; exit 2 ;; \
    esac \
    && curl -fsSL --retry 5 --retry-max-time 120 --connect-timeout 20 --max-time 180 \
        -o /tmp/jdk.tgz "https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21.0.13.1%2B2/OpenJDK21U-jdk_${arch}_linux_hotspot_21.0.13.1_2.tar.gz" \
    && printf '%s  %s\n' "$jdk_sha" /tmp/jdk.tgz | sha256sum --check \
    && mkdir /opt/build-jdk \
    && tar -xzf /tmp/jdk.tgz --strip-components=1 -C /opt/build-jdk \
    && rm /tmp/jdk.tgz
RUN (curl -fsSL --retry 2 --retry-max-time 120 --connect-timeout 15 --max-time 90 \
        -o /tmp/maven.zip https://repo.maven.apache.org/maven2/org/apache/maven/apache-maven/3.9.16/apache-maven-3.9.16-bin.zip \
     || curl -fsSL --retry 2 --retry-max-time 900 --connect-timeout 20 --max-time 300 \
        -o /tmp/maven.zip https://archive.apache.org/dist/maven/maven-3/3.9.16/binaries/apache-maven-3.9.16-bin.zip) \
    && printf '%s  %s\n' ed41650d42485cfc243fad22158caf9cbb5dc408ce7a09ddb94dd42a019de929ca43065bfa450612cf12bf78b5cafa3884b96c090de326ff590448c933454af3 /tmp/maven.zip | sha512sum --check \
    && unzip -q /tmp/maven.zip -d /opt \
    && rm /tmp/maven.zip
ENV JAVA_HOME=/opt/build-jdk \
    PATH=/opt/build-jdk/bin:$PATH \
    CI=true \
    WIREIT_PARALLEL=1 \
    MAVEN_OPTS="-Xmx1150m -XX:ActiveProcessorCount=2 -Djava.awt.headless=true" \
    NODE_OPTIONS=--max-old-space-size=1096
ENV PATH=/opt/apache-maven-3.9.16/bin:$PATH
RUN java -version && mvn --version
LABEL org.opencontainers.image.source="https://github.com/erp4us-org/erp4us" \
      org.opencontainers.image.title="ERP4US Java Maven CI builder" \
      org.opencontainers.image.version="jdk21.0.13.1_2-maven3.9.16"
