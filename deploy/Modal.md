# Modal에서 일반 Chrome으로 10분마다 확인하기

Linux의 가상 화면(Xvfb)에서 전체 Chrome for Testing을 실행합니다. Rust CLI가 한 차례 확인을 마치면 컨테이너를 종료합니다. 예약 작업은 매시 0·10·20·30·40·50분에 시작하도록 설정합니다. PC를 꺼도 예약은 유지됩니다. 서버가 요청 제한을 알리면 해당 대기 기한을 먼저 지킵니다.

**기본 모드는 시험 전용입니다.** [네이버 서비스 접근 정책](https://policy.naver.com/policy/disclaimer.html)과 [대상 사이트 수집 규칙](https://brand.naver.com/robots.txt)에서 허용된 상품만 자동으로 조회하세요. 일반 구매자 자격만으로는 자동 조회 권한을 확인할 수 없습니다. 권한이 없다면 2단계의 로컬 상품 시험까지만 진행하세요.

## 1. 계정과 비용 차단

1. [Modal](https://modal.com/)에서 Starter 계정을 만들고 [결제수단](https://modal.com/docs/guide/billing)을 등록합니다. 본인이 소유한 전용 워크스페이스에서 작업하세요.
2. [Usage & Billing](https://modal.com/settings/usage)에서 이번 달에 적용되는 [Starter 컴퓨팅 크레딧](https://modal.com/pricing)을 확인합니다. 월 30달러 기준으로 **Workspace budget(사용량 한도)은 25달러 이하**, **Spend limit(크레딧 적용 후 실제 지출 한도)은 0달러**로 설정하고 저장된 값을 다시 확인합니다. 다른 사용량도 같은 예산에서 차감됩니다.
3. **0달러 상한이 지원되지 않거나 적용 여부가 불분명하면 이미지 빌드와 배포를 진행하지 마세요.** [두 한도의 차이](https://modal.com/docs/guide/budgets)를 확인하세요. 한도 도달 시 알림도 중단될 수 있습니다. 코드가 계정의 결제 설정을 변경하거나 읽지 않습니다. 아래 확인 변수는 사용자의 확인을 기록하는 용도입니다.

31일간 최대 4,464회가 예약됩니다. 물리 CPU 1코어와 메모리 2GiB를 매회 180초 전부 쓰면 공식 단가 기준 약 14.09달러입니다. 시작 시간, 이미지 빌드, 저장 공간, 네트워크, 중단 후 재할당과 다른 앱 사용량은 이 추정에서 제외됩니다. 결제 차단은 계정 설정에서 적용해야 합니다.

## 2. 네이버 접속 없이 시험하기

저장소 루트의 PowerShell에서 실행합니다. 인증은 브라우저를 사용할 수 있을 때 직접 진행하세요. 키와 카드는 저장소나 채팅에 입력하지 않습니다.

```powershell
python -m venv .venv
.venv\Scripts\python.exe -m pip install modal==1.7.1
.venv\Scripts\python.exe -m modal setup
$env:RESTOCK_LIMITS_CONFIRMED = 'yes'
$env:RESTOCK_MODE = 'smoke'
.venv\Scripts\python.exe -m modal run deploy/modal_job.py::smoke
```

이 명령은 이미지를 빌드하고 Modal에서 한 번만 실행하므로 크레딧을 사용합니다. 외부 네트워크가 차단된 시험 함수가 로컬 서버에서 상품 4개를 열고 두 옵션을 동시에 재입고시킵니다. 선택한 한 건만 로컬 수신기에 전달되는지, Chrome 실행 인수에 Headless가 없는지 검사합니다. 상품 설정, 실제 알림 키, 운영 DB는 연결하지 않습니다. 브라우저 실행에 실패하면 배포를 중단하세요.

클라우드에 연결하지 않고 설정과 상태 저장만 시험하려면 SDK 설치 후 `python -m unittest -v deploy.test_modal_job`을 가상환경에서 실행합니다. `RESTOCK_TEST_BIN`에 빌드한 Rust CLI의 전체 경로를 지정하면 저장된 대기 기한을 실제 CLI로도 검사합니다.

## 3. 권한이 있는 상품만 예약하기

시험을 통과하고 대상 상품의 자동 접근 권한을 확인한 경우에만 진행합니다. Modal의 같은 환경에 `restock-settings`라는 [Secret](https://modal.com/docs/guide/secrets)을 만들고 다음 값을 넣습니다.

| 키 | 내용 |
|---|---|
| `RESTOCK_STORES_JSON` | Rust 설정의 `stores` 배열만 한 줄 JSON으로 입력 |
| `DISCORD_WEBHOOK_URL` | Discord 알림을 받는 경우에만 입력 |
| `TELEGRAM_BOT_TOKEN`, `TELEGRAM_CHAT_ID` | Telegram 알림을 받는 경우 두 값 모두 입력 |

알림 채널은 하나 이상 필요합니다. 상품별로 `id` 또는 `url` 하나를 사용합니다. 아래는 형식 예시이며 실제 등록 정보로 교체해야 합니다.

```json
[{"slug":"example-store","channel_id":"replace-me","products":[{"name":"예시 상품","id":"1234567890"}]}]
```

```powershell
$env:RESTOCK_MODE = 'scheduled'
$env:RESTOCK_ACCESS_CONFIRMED = 'yes'
.venv\Scripts\python.exe -m modal deploy deploy/modal_job.py
```

배포 후 Modal의 `restock-scheduled` 앱에서 다음 실행 시각, 로그와 사용량을 확인합니다. 처음 관측한 상품과 옵션은 기준값으로만 기록합니다. 다음 실행부터 품절이 구매 가능으로 전환되면 알립니다. PC의 등록 목록과 색상·사이즈 선택은 자동으로 옮겨지지 않습니다. 서버는 등록한 상품의 모든 옵션을 감시합니다.

## 4. 중지와 복구

- 중지하려면 실행 중인 조회가 끝난 뒤 `.venv\Scripts\python.exe -m modal app stop restock-scheduled`를 실행합니다. 같은 저장소를 동시에 쓰는 앱을 복제하지 마세요.
- 예약 작업은 컨테이너 1개, 작업 시간 180초, 프로세스 대기 130초, 자동 재시도 0회로 제한합니다. [플랫폼이 실행을 중단](https://modal.com/docs/guide/preemption)하는 경우가 있어 정시 실행이나 정확히 한 번의 외부 발송을 보장하지 않습니다.
- [Modal Volume](https://modal.com/docs/guide/volumes) `restock-state`에는 마지막 SQLite 백업과 실행 시각 구간을 저장합니다. 실행할 때마다 로컬 디스크에 복원하고 종료 뒤 미발송 알림, 재고와 요청 제한 기한을 백업합니다. 일부 미확인은 경고로 남고, 전체 미확인이나 드라이버 오류는 실패로 기록됩니다.
- `running`이 남아 있으면 중복 발송과 대기 기한 유실을 막기 위해 다음 조회를 차단합니다. 앱을 중지하고 마지막 로그, 발송 내역과 백업을 확인합니다. 미확정된 요청 제한이 있으면 먼저 해소한 뒤, 실행 중인 작업이 없을 때에만 Volume의 `running` 파일을 제거하고 다시 배포하세요. 백업이 깨졌다면 먼저 정상 백업을 복원해야 합니다.
- 설정을 바꾸려면 Secret을 수정하고 같은 앱에 다시 배포합니다. 비용 차단을 유지하려면 매월 크레딧과 지출 한도를 확인하세요.
