/// 全部领域。接入新领域：在这里加一行。
enum Domains {
    static let all: [any ShellDomain.Type] = [
        InterfaceDomain.self,
        SessionDomain.self,
        HostUpdateDomain.self,
        HostsDomain.self,
        PrefsDomain.self,
        CaptureDomain.self,
        SystemDomain.self,
        LanDomain.self,
        ImageDomain.self,
        DiagnosticsDomain.self,
        FilesDomain.self,
        NotifyDomain.self,
        TransferDomain.self,
    ]
}
