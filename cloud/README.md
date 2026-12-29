# 다시입고 · 초대형 옵션 재고판

운영자가 네이버 브랜드스토어 상품 페이지를 직접 확인한 뒤 상태를 기록합니다. 같은 주소와 옵션을
구독한 회원에게 재입고 기록이 생기고, 웹 푸시를 설정한 회원에게는 모바일 알림도 보냅니다.
**자동 수집은 실행하지 않습니다.** 서버는 상품 URL을 열지 않으며 외부 재입고 알리미, 네이버 계정,
로그인 세션이나 쿠키를 사용하지 않습니다. 운영자가 기록하지 않은 변동은 감지할 수 없습니다.
화면의 확인 시각은 운영자가 기록한 시각입니다.

## 운영하기

1. 운영자가 **초대 관리**에서 이메일을 추가합니다. 아래 Access 정책에도 같은 이메일을 추가하고
   사이트 주소를 직접 공유합니다. 앱에서 초대 메일을 보내지 않습니다.
2. 회원은 이메일 인증 후 **상품 등록**에서 브랜드스토어 주소와 개인 상품명, 옵션명을 입력합니다.
   PC·모바일 주소는 한 주소로 통일하고 검색 매개변수를 제거합니다. 표시된 조합을 동일하게 입력하세요.
   예를 들어 `검정 / 270`과 `검정 270`은 다른 구독입니다. 단일 상품은 `기본`을 권장합니다.
3. 운영자는 **재고 관리**의 링크에서 상품과 옵션을 확인합니다. 상품 전체와 해당 옵션이 모두 구매
   가능할 때만 **구매 가능**을 누릅니다. 옵션 삭제, 접근 제한, 판단 불가는 **미확인**으로 둡니다.
   운영자는 공유 URL과 옵션, 초대 명단을 봅니다. 회원 개인의 상품명과 읽음 상태는 제공하지 않습니다.
4. **품절 → 구매 가능** 전환마다 알림함을 갱신합니다. 최초 구매 가능 기록에는 알리지 않습니다.
   미확인은 마지막 확정 상태를 보존합니다. 그사이 다른 운영자 탭에서 변경했다면 새로고침하세요.
   알림을 끈 구독은 새 기록과 푸시를 받지 않습니다. 이전 알림과 현재 상태가 다를 수 있습니다.
5. **내 계정**에서 이 기기로 푸시를 받거나 해제합니다. iOS/iPadOS 16.4 이상에서는 Safari에서
   홈 화면에 추가한 뒤 실행하고 알림을 허용하세요. 공용 기기에서는 로그아웃 전에 푸시를 해제하세요.
6. 초대를 취소하면 그 계정의 구독, 푸시 등록, 알림을 삭제하고 다음 요청부터 차단합니다.
   Access 허용 목록에서도 제거하고 필요하면 Access 세션을 해지하세요. 이미 전송한 알림은 회수할 수 없습니다.
   운영자 이메일 교체 시에도 기존 계정을 양쪽에서 제거하세요.

## 로컬 검증

Node.js 24, Rust stable, npm과 아래 빌드 도구가 필요합니다. 명령은 `cloud/`에서 실행합니다.

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.131 --locked
npm ci
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --target wasm32-unknown-unknown -- -D warnings
cargo test --locked
npx wrangler d1 migrations apply restock-notes --local
npm test
```

`npm test`는 Wrangler의 배포 모의 실행으로 실제 Wasm 번들을 만든 다음 Miniflare에서 검증합니다.
테스트마다 격리된 D1과 임시 서명 키를 쓰며 Access 공개 키와 푸시 전송을 로컬에서 모의합니다.
실서비스 키나 Cloudflare 가입은 필요하지 않습니다. Windows에서 로컬 요청 제한 모듈이 경로 길이
오류를 내면 프로젝트 또는 TEMP와 TMP 경로를 짧게 지정하세요. 로컬 개발 서버에도 인증 우회는 없습니다.

## 처음 배포할 때

[Workers Free](https://developers.cloudflare.com/workers/platform/limits/)와
[Cloudflare Zero Trust Free](https://www.cloudflare.com/plans/zero-trust-services/)를 사용합니다.
운영자가 직접 Cloudflare에 가입하고 인증해야 합니다. 별도 도메인 없이 기본 workers.dev 주소를 쓸 수 있습니다.
유료 플랜을 활성화할 필요가 없습니다. 실제 가입 과정에서 결제 수단 요구가 뜨면 먼저 선택한 플랜을 확인하세요.

1. `npx wrangler login`으로 로그인하고 `npx wrangler d1 create restock-notes`로 빈 D1을 만듭니다.
   `wrangler.jsonc`를 Git에서 제외된 `wrangler.local.jsonc`로 복사해 DB의 `database_id`만 실제 값으로 바꿉니다.
   자동으로 바인딩 추가를 제안하면 기존 DB 항목과 중복되지 않게 합니다. 이 스키마는 신규 배포용입니다.
2. 아래 명령으로 새 D1에 스키마를 적용하고 Worker를 등록합니다. 배포 직후에는 로그인 설정이 없어
   503을 반환합니다. 배포를 반복할 때도 같은 로컬 설정 파일을 사용하세요.

```sh
npx wrangler d1 migrations apply restock-notes --remote --config wrangler.local.jsonc
npx wrangler deploy --config wrangler.local.jsonc
```

3. [Cloudflare Access](https://developers.cloudflare.com/workers/configuration/cloudflare-access/)에서
   Worker의 운영 주소와 미리보기를 모두 보호합니다. [이메일 일회용 PIN](https://developers.cloudflare.com/cloudflare-one/integrations/identity-providers/one-time-pin/)을
   활성화하고 Allow 정책에는 운영자와 초대할 이메일만 지정합니다. Everyone이나 Bypass 규칙을 두지 마세요.
   Access 애플리케이션의 AUD와 팀 이름을 확인합니다.
4. 아래 명령의 프롬프트에 차례로 팀 이름(`demo.cloudflareaccess.com`이면 `demo`), 애플리케이션 AUD,
   운영자 이메일을 입력합니다. 첫 운영자 로그인 때 운영자 행이 생성됩니다. Worker가 요청마다
   [Access 서명과 발급자, 대상, 만료](https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/validating-json/)를 검증한 뒤 D1 초대 명단을 확인합니다.

```sh
npx wrangler secret put ACCESS_TEAM --config wrangler.local.jsonc
npx wrangler secret put ACCESS_AUD --config wrangler.local.jsonc
npx wrangler secret put OWNER_EMAIL --config wrangler.local.jsonc
```

5. 웹 푸시를 켜려면 아래 연락처를 운영자의 실제 주소로 바꿔 **최초 한 번만** 실행합니다.
   생성한 VAPID 키는 표준 입력을 통해 Worker 비밀값으로만 전달합니다. 명령을 다시 실행해 키가
   바뀌면 기존 브라우저 구독을 제거하고 다시 등록해야 합니다. 키를 로그나 저장소에 남기지 마세요.
   생략해도 앱 내 알림함은 작동합니다.

```sh
node vapid.mjs mailto:admin@example.org | npx wrangler secret bulk --config wrangler.local.jsonc
```

6. 실제 운영 전 운영자와 초대 회원이 각각 브라우저 한 개씩 로그인해 테스트용 옵션을 등록합니다.
   품절, 구매 가능 순으로 기록하고 알림함, 휴대폰 푸시, 초대 취소 후 접근 거부를 확인합니다.
   테스트용 옵션은 삭제하세요.

## 무료 범위와 전달 지연

- 운영자 포함 20명, 계정당 20개 옵션, 푸시 기기 한 대는 이 앱의 초기 운영 한도입니다.
  마지막 구독이 삭제되면 해당 공유 항목도 삭제합니다. 옵션마다 최근 알림 한 건만 보관합니다.
- [Rate Limiting 바인딩](https://developers.cloudflare.com/workers/runtime-apis/bindings/rate-limit/)은
  사용자별 API 요청을 분당 60회로 제한합니다. 지역별 근사치로 계정 전체의 일일 할당량을 보장하지 않습니다.
  다른 Worker에서 같은 namespace를 쓰고 있다면 별도 숫자로 변경하세요.
- 푸시는 기록 직후 최대 4건을 처리하고 남은 작업을 매분 최대 4건씩 처리합니다.
  이 예약 실행은 네이버 조회를 하지 않습니다. 일시적인 오류는 2분 간격으로 최대 총 3회 시도하며
  15분이 지난 대기 작업은 건너뜁니다. 재품절, 미확인, 읽음, 음소거 시 대기 푸시를 취소합니다.
  이미 전달 중인 작업까지 취소되지는 않습니다. 잠금 화면에는 개인 상품명과 계정 정보를 넣지 않습니다.
- 푸시 전송 대상은 지원하는 브라우저의 Google, Mozilla, Apple 푸시 주소로 제한합니다.
  각 브라우저의 표준 전송 서비스를 사용합니다. 푸시 수신 여부는 네트워크와 기기 설정에 따라 달라집니다.
- 매분 실행하면 하루 1,440회입니다. 업데이트 대기열의 인덱스를 사용하고 대시보드는 자동 폴링 없이
  화면 복귀, 새로고침, 알림 수신 시 갱신합니다. 정적 파일도 로그인 검증을 거쳐 Worker 요청을 사용합니다.
  [D1 사용량](https://developers.cloudflare.com/d1/platform/pricing/)과 Workers 요청·CPU 한도는 다른 앱과 공유하므로
  실제 트래픽과 CPU 시간은 배포 후 대시보드에서 확인하세요. 무료 한도 초과 시 요청이나 발송이 실패할 수 있습니다.
