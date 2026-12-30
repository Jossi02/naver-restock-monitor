self.addEventListener("push", (event) => {
  event.waitUntil(
    (async () => {
      const tag = event.data?.json().tag;
      await self.registration.showNotification("다시입고", {
        body: "관심 옵션이 재입고됐습니다. 알림함에서 확인하세요.",
        tag,
      });
      for (const client of await self.clients.matchAll({ type: "window", includeUncontrolled: true }))
        client.postMessage("refresh");
    })(),
  );
});

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  event.waitUntil(self.clients.openWindow("/#inbox"));
});
