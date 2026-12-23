# 멀티 모델 게이트웨이 레퍼런스

2026-12-20 기준 공식 문서 비교. Manta Serve의 첫 적용 대상은 네이티브 Manta와 이를 실행하는 Fin이다. 한 번 실행된 도구 호출을 다시 생성하거나 한 요청의 비용을 두 번 세지 않는 것이 중요하다.

| 참고 서비스 | 문서에서 확인한 동작 | Manta Serve에 적용할 판단 |
|---|---|---|
| OpenRouter | 요청별 공급자 순서·허용 목록과 필요한 파라미터 지원 여부를 지정할 수 있다. 응답 헤더 전송 뒤 발생한 Chat Completions 실패는 SSE 오류 청크로 알린다. [공급자 선택](https://openrouter.ai/docs/guides/routing/provider-selection) · [스트리밍 오류](https://openrouter.ai/docs/api_reference/streaming) | 현재는 관리자가 설정한 별칭 안에서만 전환한다. 실공급자 추가 전에는 Fin 도구 호출·스트리밍·데이터 전송 범위가 맞는 후보끼리 묶는다. 현재 중단은 연결 종료로 전달하며 SSE 오류 청크를 합성하지 않는다. |
| LiteLLM Proxy | 같은 모델 그룹 안에서 배포 대상을 재시도하고, 그룹 간 전환은 별도 정책으로 처리한다. 가상 키나 팀의 지출 한도는 여러 모델에 걸쳐 적용할 수 있다. [요청 처리 구조](https://docs.litellm.ai/docs/proxy/architecture) · [장애 전환](https://docs.litellm.ai/docs/proxy/reliability) · [비용 추적](https://docs.litellm.ai/docs/proxy/cost_tracking) | Serve는 별칭 한 건에 후보를 최대 두 개만 둔다. Manta의 클라이언트 재시도까지 더해진 총 시도 수는 별도 검증 대상이다. 공급자 시도와 최종 요청을 구분해야 향후 요청 수나 예산을 집계할 때 이중 계산을 피할 수 있다. |
| Cloudflare AI Gateway | Universal endpoint는 오류나 지정 시간 초과에 다음 후보로 전환할 수 있고 성공 단계를 헤더로 제공한다. 본문 저장만 꺼도 토큰·비용·지연 메타데이터를 남길 수 있다. [전환 조건](https://developers.cloudflare.com/ai-gateway/configuration/fallbacks/) · [로그 본문 제어](https://developers.cloudflare.com/ai-gateway/observability/logging/) | Serve는 원격 504와 자체 생성 제한 초과를 구분한다. 자체 제한을 넘긴 요청은 공급자에서 이미 실행 중일 수 있어 재전송하지 않는다. 단계는 trace별 시도 순번으로 찾고 원문을 저장하는 옵션은 두지 않는다. |

## 설계에 반영한 범위

- **응답 시작 전 전환** — 고정 모델 ID로 보낸 요청은 그 모델에서 종료된다. 별칭 요청은 공급자의 명시적 일시 오류 또는 Serve에서 생성이 시작되지 않은 수용 실패 때만 다음 후보로 이동한다. 스트림을 보낸 뒤에는 같은 요청을 다른 공급자로 보내지 않는다.
- **관측 단위** — 공급자 시도마다 공급자·실제 모델·결과·경과 시간·토큰·추정 비용을 기록한다. 최종 요청에는 별칭과 전체 경과 시간을 기록한다. 실패한 시도까지 무료였다고 단정할 수 없으므로 사용량이나 단가가 미상인 비용은 `null`이다. OpenRouter도 사용량 미보고와 실제 과금 여부를 구분한다. [사용량 회계](https://openrouter.ai/docs/cookbook/administration/usage-accounting)
- **다음 검증 우선순위** — 공급자별 기능·데이터 정책 적합성, Manta까지 포함한 요청당 시도 상한, Reef에서 추정 비용과 실제 청구액을 대조하는 순서가 적절하다. 가격·지연 최적화는 후보 간 비교가 가능한 실측이 쌓인 뒤 판단한다.

이 비교는 제품 문서 조사다. 이번 검증에서 측정한 값은 모의 공급자와 로컬 Serve의 동작이며 세 제품의 실측 성능이나 청구액은 비교하지 않았다.
