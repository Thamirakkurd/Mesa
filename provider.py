open("p.sql", "w").write("INSERT OR REPLACE INTO provider_configs(provider_id,display_name,base_url,enabled,default_model,custom_models_json) VALUES('custom','Test service','http://10.0.2.2:9100/v1',1,'fake-1','[\"fake-1\"]');\nSELECT * FROM provider_configs;\n")
adb("push", "p.sql", "/data/local/tmp/p.sql"); print(sh(f"sqlite3 {FILES}/mesa.db < /data/local/tmp/p.sql"))
if V == "role":
    open("stub.gguf", "wb").write(b"GGUF" + b"\0" * 4096); adb("push", "stub.gguf", "/data/local/tmp/stub.gguf")
    for tree in ("ubuntu", "rootfs"):
        d = f"{FILES}/{tree}/root/.mesa"; sh(f"mkdir -p {d}/models; cp /data/local/tmp/stub.gguf {d}/models/x.gguf; chown -R {own} {d}; restorecon -R {d}")
