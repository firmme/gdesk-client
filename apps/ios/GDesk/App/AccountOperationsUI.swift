import SwiftUI

struct AccountAuditPage:View {
    @EnvironmentObject var store:DeskStore
    @State private var editing:UInt64?
    @State private var removeHookOwner:UInt64?
    var body:some View{
        List {
            if !store.connected{
                Section{
                    Label("账号服务未连接",systemImage:"wifi.slash")
                    Button("重新连接"){store.reconnectCoordinator()}
                }
            }else if !store.isLoggedIn{
                ContentUnavailableView("登录后查看连接日志",systemImage:"person.crop.circle",description:Text("本账号近期的连接记录和通知设置会在这里显示。"))
            }else if store.accountOps.auditSupported==false{
                ContentUnavailableView("服务器暂不支持连接日志",systemImage:"clock.badge.exclamationmark",description:Text("请更新 GDesk 服务器。"))
            }else if store.accountOps.auditSupported==nil{
                ProgressView("正在读取服务能力…")
            }else{
                notifications
                history
            }
        }.navigationTitle("连接日志与通知").accessibilityIdentifier("audit.screen")
        .onAppear{store.requestAudit()}
        .onChange(of:store.account?.user){_,_ in editing=nil;removeHookOwner=nil;store.requestAudit()}
        .onChange(of:store.accountOps.auditSupported){_,value in if value==true{store.requestAudit()}}
        .refreshable{store.requestAudit()}
        .sheet(item:Binding(get:{editing.map{HookEditorToken(owner:$0)}},set:{if $0==nil{editing=nil}})){
            WebhookEditor(owner:$0.owner).environmentObject(store)
        }
        .confirmationDialog("移除此账号保存的 Webhook？",
            isPresented:Binding(get:{removeHookOwner != nil},set:{if !$0{removeHookOwner=nil}}),
            titleVisibility:.visible,presenting:removeHookOwner){owner in
                Button("移除并关闭通知",role:.destructive){
                    if !store.changeNotification(user:owner,remove:true){store.show("通知设置未修改，请检查账号状态。")}
                    removeHookOwner=nil
                }
                Button("取消",role:.cancel){removeHookOwner=nil}
            }message:{_ in Text("账号下所有设备将停止使用此机器人。")}
    }
    @ViewBuilder private var notifications:some View {
        Section{
            if let owner=store.account?.user{
                let ops=store.accountOps
                let has=ops.modernFeishu ? ops.feishu?.has_webhook:ops.legacyFeishu
                if ops.modernFeishu,let state=ops.feishu{
                    Toggle("启用飞书通知",isOn:Binding(get:{state.enabled},set:{value in
                        if !store.changeNotification(user:owner,enable:value){store.show("通知设置未修改，请检查账号状态。")}
                    })).disabled(!state.has_webhook || ops.notificationBusy || !store.accountCanManage)
                        .accessibilityIdentifier("feishu.enabled")
                    if !state.has_webhook{Text("先添加 Webhook，再开启通知。").font(.footnote).foregroundStyle(.secondary)}
                }else if ops.modernFeishu{
                    Text("等待服务器返回通知状态…").foregroundStyle(.secondary)
                }else{
                    LabeledContent("飞书通知",value:has.map{$0 ? "已开启":"未设置"} ?? "未读取")
                    Text("此服务器版本不支持保留链接的独立开关。").font(.footnote).foregroundStyle(.secondary)
                }
                Button(has==true ? "更换 Webhook":"添加 Webhook"){editing=owner}
                    .disabled(ops.notificationBusy || !store.accountCanManage)
                    .accessibilityIdentifier("feishu.edit")
                if has==true{
                    Button("移除 Webhook…",role:.destructive){removeHookOwner=owner}
                        .disabled(ops.notificationBusy || !store.accountCanManage)
                }
                Button("刷新通知状态"){store.requestNotificationState()}.disabled(ops.notificationBusy)
                if ops.notificationBusy && ops.notificationProblem.isEmpty{ProgressView("等待服务器确认…")}
                if !ops.notificationProblem.isEmpty{
                    Text(ops.notificationProblem).font(.footnote).foregroundStyle(.secondary)
                    Button("重新连接查看状态"){store.reconnectCoordinator()}
                }
            }
        }header:{Text("飞书通知")}footer:{Text("会话被确认打开时通知。同账号设备共享通知设置；Webhook 保存到账号服务器后不再显示。")}
    }
    @ViewBuilder private var history:some View{
        Section{
            if let records=store.accountOps.records{
                if records.isEmpty{Text("暂无连接记录。").foregroundStyle(.secondary)}
                ForEach(Array(records.enumerated()),id:\.offset){_,record in
                    VStack(alignment:.leading,spacing:5){
                        Text(record.caller+" → "+record.target).font(.headline).lineLimit(3)
                        Text(record.kindTitle+" · "+record.status).font(.subheadline).foregroundStyle(.secondary)
                        if let date=record.date{Text(date,format:.dateTime.year().month().day().hour().minute().second()).font(.caption).foregroundStyle(.secondary)}
                        else{Text("时间未知").font(.caption).foregroundStyle(.secondary)}
                    }.padding(.vertical,4)
                }
            }else if store.accountOps.auditBusy && store.accountOps.auditProblem.isEmpty{ProgressView("正在读取连接记录…")}
            if !store.accountOps.auditProblem.isEmpty{
                Text(store.accountOps.auditProblem).font(.footnote).foregroundStyle(.secondary)
                Button("重新连接"){store.reconnectCoordinator()}
            }
        }header:{HStack{Text("连接记录");Spacer();Button("刷新"){store.requestAudit()}.disabled(store.accountOps.auditBusy)}}
    }
}
private struct HookEditorToken:Identifiable{let owner:UInt64;var id:UInt64{owner}}
private struct WebhookEditor:View{
    @EnvironmentObject var store:DeskStore
    @Environment(\.dismiss) var dismiss
    let owner:UInt64
    @State private var draft=""
    @State private var problem=""
    var body:some View{
        NavigationStack{
            Form{
                Section{
                    SecureField("飞书机器人 Webhook",text:$draft)
                        .textInputAutocapitalization(.never).autocorrectionDisabled()
                        .keyboardType(.URL).privacySensitive().accessibilityIdentifier("feishu.webhook")
                    if !problem.isEmpty{Text(problem).foregroundStyle(.red).font(.footnote)}
                }footer:{Text("只发送给当前已登录的 GDesk 账号服务器。不会直接调用机器人，也不会显示已保存的链接。")}
            }.navigationTitle("飞书通知")
            .toolbar{
                ToolbarItem(placement:.cancellationAction){Button("取消"){draft="";dismiss()}}
                ToolbarItem(placement:.confirmationAction){Button("保存"){
                    guard DeskAccountCommand.webhookValue(draft) != nil else{problem="请输入官方飞书或 Lark 自定义机器人 HTTPS 链接。";return}
                    let sent=store.changeNotification(user:owner,hook:draft)
                    draft=""
                    if sent{dismiss()}else{problem="请求未送出，通知设置未被确认修改。"}
                }.disabled(draft.isEmpty || !store.accountCanManage || store.account?.user != owner)}
            }
        }.onDisappear{draft=""}
        .onChange(of:store.account?.user){_,value in if value != owner{draft="";dismiss()}}
        .onChange(of:store.connected){_,connected in if !connected{draft="";dismiss()}}
    }
}
struct AccountDevicesPage:View {
    @EnvironmentObject var store:DeskStore
    @State private var selection:DeskRemoval?
    var body:some View{
        List{
            if !store.isLoggedIn {
                ContentUnavailableView("登录后管理设备",systemImage:"desktopcomputer",description:Text("在此查看当前账号授权的设备和后台服务。"))
            }else{
                ForEach(store.devices){device in
                    Section(device.name){
                        ForEach(device.peers){peer in
                            HStack(alignment:.top,spacing:10){
                                VStack(alignment:.leading,spacing:5){
                                    let local=peer.id==store.localID
                                    Text(peer.roleTitle+(local ? " · 本机":"")).font(.headline)
                                    Text((peer.online ? "在线":"离线")+" · "+(peer.app_version ?? "版本未知")).font(.caption).foregroundStyle(.secondary)
                                    Text(String(peer.id.prefix(12))+"…").font(.caption.monospaced()).foregroundStyle(.secondary)
                                    if !peer.online,let ip=peer.last_ip?.nonEmpty{Text(ip).font(.caption).textSelection(.enabled)}
                                }
                                Spacer()
                                if peer.id==store.localID{
                                    Text("通过退出登录管理").font(.caption).foregroundStyle(.secondary)
                                }else if store.removing?.id==peer.id{
                                    ProgressView().accessibilityLabel("等待移除确认")
                                }else{
                                    Button("移除",role:.destructive){
                                        if let user=store.account?.user{selection=DeskRemoval(id:peer.id,owner:user,name:peer.title,role:peer.roleTitle)}
                                    }.buttonStyle(.borderless)
                                        .disabled(!store.accountCanManage || store.removing != nil)
                                        .accessibilityLabel("移除 "+peer.title+" "+peer.roleTitle)
                                }
                            }.padding(.vertical,4)
                        }
                    }
                }
                if store.devices.isEmpty{Text("暂无设备。").foregroundStyle(.secondary)}
                Section{Button("刷新设备列表"){store.reconnectCoordinator()}}
            }
        }.navigationTitle("管理设备").accessibilityIdentifier("devices.manage")
        .confirmationDialog("撤销设备授权并断开会话？",
            isPresented:Binding(get:{selection != nil},set:{if !$0{selection=nil}}),
            titleVisibility:.visible,presenting:selection){request in
                Button("移除设备并断开",role:.destructive){store.removeDevice(request);selection=nil}
                Button("取消",role:.cancel){selection=nil}
            }message:{request in Text(request.name+" · "+request.role+" · "+String(request.id.prefix(12))+"…\n仅撤销该设备记录，需重新登录才能恢复授权。")}
        .onChange(of:store.account?.user){_,_ in selection=nil}
    }
}
