import SwiftUI

/// The application shelf belongs to a device's details rather than the first-level device list.
struct ShortcutGrid:View {
    @EnvironmentObject var store:DeskStore
    let device:DeskDevice
    @State private var remove:DeskCatalogEntry?
    var body:some View{
        LazyVGrid(columns:[GridItem(.adaptive(minimum:84),spacing:10)],spacing:10){
            Button{store.start(device,windows:true)}label:{
                VStack(spacing:6){
                    Image(systemName:"macwindow.on.rectangle").font(.system(size:26)).foregroundStyle(.tint)
                        .frame(width:42,height:42)
                    Text("应用").font(.caption).lineLimit(1)
                }.frame(maxWidth:.infinity,minHeight:80).background(.thinMaterial,in:RoundedRectangle(cornerRadius:12))
            }.buttonStyle(.plain).accessibilityIdentifier("apps.running")
            ForEach(store.shortcutsFor(device.id)){app in
                Button{store.start(device,app:app)}label:{AppTile(app:app)}
                    .buttonStyle(.plain)
                    .contextMenu{Button("移除快捷入口",role:.destructive){remove=app}}
                    .accessibilityIdentifier("apps.shortcut."+app.id)
            }
            Button{store.scanApps(device)}label:{
                VStack(spacing:6){Image(systemName:"plus").font(.system(size:26,weight:.medium))
                    .foregroundStyle(.tint).frame(width:42,height:42)
                    Text("添加应用").font(.caption).lineLimit(1)
                }.frame(maxWidth:.infinity,minHeight:80).background(.thinMaterial,in:RoundedRectangle(cornerRadius:12))
            }.buttonStyle(.plain).accessibilityIdentifier("apps.add").disabled(store.shortcutsFor(device.id).count>=96)
        }.padding(.vertical,4)
        .confirmationDialog(remove.map{"移除「"+$0.name+"」的快捷入口？"} ?? "",
            isPresented:Binding(get:{remove != nil},set:{if !$0{remove=nil}}),titleVisibility:.visible){
            Button("移除",role:.destructive){if let app=remove{store.removeShortcut(app.id,machine:device.id)};remove=nil}
            Button("取消",role:.cancel){remove=nil}
        }message:{Text("只移除本机保存的快捷方式，不卸载电脑上的应用。")}
    }
}

/// Uniform tile size, bounded async image decode, icon fallback for apps without artwork.
struct AppTile:View {
    let app:DeskCatalogEntry
    var body:some View{
        VStack(spacing:5){
            ArtPreview(art:app.icon_png,small:true).frame(width:42,height:42)
            Text(app.name).font(.caption).multilineTextAlignment(.center).lineLimit(2)
                .frame(height:30,alignment:.top)
        }.padding(.horizontal,4).frame(maxWidth:.infinity,minHeight:85)
            .background(.thinMaterial,in:RoundedRectangle(cornerRadius:12))
            .contentShape(Rectangle()).accessibilityLabel(app.name)
    }
}
struct CatalogPage:View {
    @EnvironmentObject var store:DeskStore
    @State private var query=""
    @State private var selected=Set<String>()
    var body:some View{
        NavigationStack{
            Group{
                if let c=store.catalog{
                    if c.loading{VStack(spacing:12){ProgressView("正在查找远端应用…")
                        Text("只扫描应用，不共享桌面或打开应用。").font(.footnote).foregroundStyle(.secondary)}.padding()}
                    else if !c.error.isEmpty{
                        ContentUnavailableView{Label("无法获取应用",systemImage:"app.badge.checkmark")}
                            description:{Text(c.error)}
                            actions:{Button("重试"){selected=[];store.retryScan(c.machine)}.disabled(!store.connected || !store.isLoggedIn)}
                    }else{catalog(c)}
                }else{ContentUnavailableView("没有扫描结果",systemImage:"app")}
            }
            .navigationTitle("添加远端应用")
            .searchable(text:$query,prompt:"搜索应用名称")
            .toolbar{
                ToolbarItem(placement:.cancellationAction){Button("取消"){store.cancelCatalog()}}
                ToolbarItem(placement:.confirmationAction){
                    if let c=store.catalog,!c.loading,c.error.isEmpty {
                        Button(selected.isEmpty ? "添加":"添加（\(selected.count)）"){store.addShortcuts(selected,catalogID:c.id)}
                            .disabled(selected.isEmpty || store.account?.user != c.user)
                            .accessibilityIdentifier("apps.confirm")
                    }
                }
            }
            .onChange(of:store.catalog?.id){_,_ in selected=[];query=""}
        }.accessibilityIdentifier("apps.catalog")
    }
    private func catalog(_ c:DeskCatalogState)->some View{
        // Account id is the same authenticated scope which requested the scan. A brief
        // reconnect after enumeration doesn't change the selected set or show fabricated peers.
        let existing=Set(store.shortcuts.entries(user:c.user,machine:c.machine).map(\.id))
        let rows=c.entries.filter{query.isEmpty || $0.name.localizedCaseInsensitiveContains(query.trimmingCharacters(in:.whitespacesAndNewlines))}
        return ScrollView {
            VStack(alignment:.leading,spacing:10){
                Text("已扫描 \(c.entries.count) 个应用 · 已选择 \(selected.count) 个").font(.subheadline.weight(.medium))
                if c.truncated{Text("远端返回的应用数量达到上限，搜索范围仅限本次扫描结果。").font(.footnote).foregroundStyle(.secondary)}
                if store.account?.user != c.user{
                    if store.connection == .offline || store.connection == .idle {
                        Button("重新连接账号服务"){store.connect()}
                    }else{
                        HStack{ProgressView().controlSize(.small);Text("等待账号重新连接…")}.font(.footnote).foregroundStyle(.secondary)
                    }
                }
                if rows.isEmpty{ContentUnavailableView("没有匹配的应用",systemImage:"magnifyingglass")}
                LazyVGrid(columns:[GridItem(.adaptive(minimum:90),spacing:12)],spacing:12){
                    ForEach(rows){app in
                        Button{
                            if selected.contains(app.id){selected.remove(app.id)}
                            else if existing.count+selected.count<96{selected.insert(app.id)}
                        }label:{
                            AppTile(app:app).overlay(alignment:.topTrailing){
                                Image(systemName:existing.contains(app.id) || selected.contains(app.id) ? "checkmark.circle.fill":"circle")
                                    .foregroundStyle(existing.contains(app.id) ? Color.secondary:Color.teal)
                                    .padding(6).accessibilityHidden(true)
                            }
                        }.buttonStyle(.plain)
                        .disabled(existing.contains(app.id) || (!selected.contains(app.id) && existing.count+selected.count>=96))
                        .accessibilityAddTraits(selected.contains(app.id) || existing.contains(app.id) ? [.isSelected]:[])
                        .accessibilityLabel(existing.contains(app.id) ? app.name+"，已添加":app.name)
                    }
                }
            }.padding(16)
        }
    }
}
