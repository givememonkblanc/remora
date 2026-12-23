# Security

Keep the gateway, operator console and metrics endpoint on loopback. Use separate operator, customer and metrics keys. Protect configuration, logs and SQLite state. Confirm each provider's actual processing location before relying on region labels. Test changes with synthetic data in the sandbox.

Do not file a public issue for a suspected vulnerability. Use private vulnerability reporting in the repository Security tab if available, or contact the maintainer privately. Include a minimal reproduction with fake keys and invented customer data. Revoke exposed credentials immediately.

취약점은 공개 이슈에 올리지 마세요. 저장소 Security 탭의 비공개 제보 기능이 활성화돼 있으면 그 경로로, 그렇지 않으면 관리자에게 비공개로 제보해 주세요. 실제 키와 고객 데이터는 제거하세요.
