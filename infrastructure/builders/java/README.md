# Java Maven CI builder

CI-only amd64 candidate, based on the existing pinned UBI/JDK/Maven inputs. Maven Central is preferred with the Apache archive as a bounded fallback; both require the identical pinned SHA-512. No credentials in the image. PRs build and scan only. Dispatch the reviewed workflow on main to publish and attest a scanned candidate; record its digest and verify trusted provenance before using it as a base image. No mutable tags in consumers. The existing Keycloak Dockerfile remains unchanged until #197 and a qualified digest are available. This is not a production release.
