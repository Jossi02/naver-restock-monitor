use crate::listing::{State, clean, product};
use serde::Deserialize;
use serde_json::{Value, json};
use worker::*;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Watch {
        url: String,
        label: String,
        variant: String,
    },
    Remove {
        id: u32,
    },
    Mute {
        id: u32,
        muted: bool,
    },
    Read {
        id: u32,
        revision: u32,
    },
    Invite {
        email: String,
    },
    Revoke {
        email: String,
    },
    Report {
        id: u32,
        revision: u32,
        state: State,
    },
}

fn error(status: u16, message: &str) -> Result<Response> {
    Ok(Response::from_json(&json!({"error": message}))?.with_status(status))
}

async fn dashboard(db: &D1Database, email: &str, admin: bool) -> Result<Response> {
    let mut queries = vec![
        db.prepare(
            "SELECT w.id, w.label, w.muted, t.url, t.variant, t.state, t.checked,
          a.created AS alert_at, a.seen, a.revision AS alert_revision
         FROM watches w JOIN targets t ON t.id=w.target LEFT JOIN alerts a ON a.watch=w.id
         WHERE w.email=? ORDER BY w.id DESC",
        )
        .bind(&[email.into()])?,
    ];
    if admin {
        queries.push(
            db.prepare("SELECT email, added FROM members WHERE email!=? ORDER BY email")
                .bind(&[email.into()])?,
        );
        queries.push(db.prepare(
            "SELECT id, url, variant, state, revision, checked FROM targets ORDER BY id DESC",
        ));
    }
    let rows = db.batch(queries).await?;
    let mut data = json!({"email":email,"admin":admin,"watches":rows[0].results::<Value>()?});
    if admin {
        data["members"] = json!(rows[1].results::<Value>()?);
        data["targets"] = json!(rows[2].results::<Value>()?);
    }
    Response::from_json(&data)
}

async fn watch(
    db: &D1Database,
    email: &str,
    url: &str,
    variant: &str,
    label: &str,
) -> Result<Response> {
    let (Some((shop, id)), Some(variant), Some(label)) =
        (product(url), clean(variant, 80), clean(label, 64))
    else {
        return error(400, "브랜드스토어 상품 주소와 상품명, 옵션을 확인하세요.");
    };
    let canonical = format!("{}{shop}/products/{id}", crate::listing::BASE);
    // D1 batches commit together. The capacity check also prevents unreferenced targets.
    let result = db
        .batch(vec![
            db.prepare(
                "INSERT INTO targets(url,variant) SELECT ?,?
          WHERE (SELECT count(*) FROM watches WHERE email=?)<20
          ON CONFLICT(url,variant) DO NOTHING",
            )
            .bind(&[canonical.as_str().into(), variant.into(), email.into()])?,
            db.prepare(
                "INSERT INTO watches(email,target,label)
          SELECT ?1,id,?2 FROM targets WHERE url=?3 AND variant=?4
          AND (SELECT count(*) FROM watches WHERE email=?1)<20
          ON CONFLICT(email,target) DO NOTHING",
            )
            .bind(&[
                email.into(),
                label.into(),
                canonical.as_str().into(),
                variant.into(),
            ])?,
        ])
        .await?;
    if result[1].meta()?.and_then(|m| m.changes) == Some(0) {
        return error(409, "이미 등록한 옵션이거나 20개 한도에 도달했습니다.");
    }
    Response::from_json(&json!({"ok":true}))
}

#[event(fetch)]
pub async fn fetch(mut req: Request, env: Env, _ctx: Context) -> Result<Response> {
    // worker.js constructs a fresh internal request after Access + membership checks.
    let Some(email) = req.headers().get("x-member")? else {
        return error(403, "초대가 필요합니다.");
    };
    let admin = req.headers().get("x-role")?.as_deref() == Some("admin");
    let db = env.d1("DB")?;
    if req.method() == Method::Get {
        return dashboard(&db, &email, admin).await;
    }
    let action = match req.json::<Action>().await {
        Ok(action) => action,
        Err(_) => return error(400, "요청 내용을 확인하세요."),
    };
    let may_notify = matches!(
        &action,
        Action::Report {
            state: State::In,
            ..
        }
    );
    let stmt = match action {
        Action::Watch {
            url,
            label,
            variant,
        } => return watch(&db, &email, &url, &variant, &label).await,
        Action::Remove { id } => db
            .prepare("DELETE FROM watches WHERE id=? AND email=?")
            .bind(&[id.into(), email.into()])?,
        Action::Read { id, revision } => db
            .prepare(
                "UPDATE alerts SET seen=1,due=NULL WHERE watch=? AND revision=? AND watch IN
          (SELECT id FROM watches WHERE email=?)",
            )
            .bind(&[id.into(), revision.into(), email.into()])?,
        Action::Mute { id, muted } => db
            .prepare("UPDATE watches SET muted=? WHERE id=? AND email=?")
            .bind(&[u32::from(muted).into(), id.into(), email.into()])?,
        _ if !admin => return error(403, "관리자만 사용할 수 있습니다."),
        Action::Invite { email: guest } => {
            let Some(guest) = crate::listing::invite(&guest) else {
                return error(400, "이메일 주소를 확인하세요.");
            };
            db.prepare(
                "INSERT INTO members(email) SELECT ? WHERE (SELECT count(*) FROM members)<20
                      ON CONFLICT(email) DO NOTHING",
            )
            .bind(&[guest.into()])?
        }
        Action::Revoke { email: guest } => db
            .prepare("DELETE FROM members WHERE email=? AND email!=?")
            .bind(&[guest.into(), email.into()])?,
        Action::Report {
            id,
            revision,
            state,
        } => {
            // Compare and swap so an old browser tab cannot overwrite a later observation.
            db.prepare(
                "UPDATE targets SET state=?1,
             confirmed=CASE WHEN ?1='unknown' THEN confirmed ELSE ?1 END,
             checked=unixepoch(),revision=revision+1 WHERE id=?2 AND revision=?3",
            )
            .bind(&[state.code().into(), id.into(), revision.into()])?
        }
    };
    if stmt.run().await?.meta()?.and_then(|m| m.changes) == Some(0) {
        return error(
            409,
            "대상이 변경되었거나 이미 초대했거나 한도에 도달했습니다. 새로고침하세요.",
        );
    }
    let response = Response::from_json(&json!({"ok": true}))?;
    if may_notify {
        response.headers().set("X-Drain-Push", "1")?;
    }
    Ok(response)
}
