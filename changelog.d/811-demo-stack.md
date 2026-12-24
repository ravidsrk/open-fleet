- **The demo app's stack is on supported versions** (#811): Prometheus 3.17, Grafana 13.4, Loki 3.7 and
  Alertmanager 0.35, each still pinned by digest, with a health check in CI for the two that had none.
  Its Python packages are refreshed too, which clears a critical advisory in certifi.
