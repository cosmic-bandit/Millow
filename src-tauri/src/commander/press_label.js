// osascript -l JavaScript. Etiketler argv ile gelir, betiğe eklenmez.
// System Events'ten öndeki süreci al. Alt öğeleri toplu AX sorgularıyla oku.
ObjC.import("ApplicationServices")
ObjC.import("AppKit")

function normalized(title) {
    return title.trim().replace(/(?:…|\.{3})$/, "").trim()
        .replace(/\s+/g, " ").replace(/[İı]/g, "i").toLowerCase()
}

function read(element, attribute) {
    const result = Ref()
    if ($.AXUIElementCopyAttributeValue(element, $(attribute), result) !== 0) return null
    return ObjC.castRefToObject(result[0])
}

const fields = $(["AXRole", "AXTitle", "AXDescription", "AXEnabled", "AXHidden", "AXChildren"])
function inspect(element) {
    const result = Ref()
    const status = $.AXUIElementCopyMultipleAttributeValues(element, fields, 0, result)
    if (status === -25202) return null // Öğe arama sırasında kayboldu.
    if (status !== 0) throw Error("Arayüz öğeleri okunamadı (" + status + ")")
    const values = ObjC.castRefToObject(result[0])
    // Desteklenmeyen alanlar dizide AXError veya kCFNull olarak döner.
    function field(index, type) {
        const value = values.objectAtIndex(index)
        return $.CFGetTypeID(value) === type ? value : null
    }
    const string = index => ObjC.unwrap(field(index, $.CFStringGetTypeID())) || ""
    const flag = index => ObjC.unwrap(field(index, $.CFBooleanGetTypeID()))
    return {
        role: string(0), title: string(1) || string(2),
        enabled: flag(3), hidden: flag(4), children: field(5, $.CFArrayGetTypeID())
    }
}

function find(root, roles, names, deadline) {
    if (!root) return null
    const stack = [root]
    let match = null
    let count = 0
    while (stack.length) {
        if (++count > 4000 || Date.now() > deadline)
            throw Error("Arayüz araması zamanında tamamlanamadı")
        const element = stack.pop()
        const info = inspect(element)
        if (!info || info.hidden) continue
        if (roles.includes(info.role) && names.includes(normalized(info.title))) {
            if (match) throw Error("Aynı adlı birden fazla öğe var")
            if (!info.enabled) throw Error("Öğe devre dışı")
            match = {element, title: info.title, role: info.role}
        }
        if (info.children) {
            const length = Number(info.children.count)
            if (length + stack.length + count > 4000)
                throw Error("Arayüzde çok fazla öğe var")
            for (let i = 0; i < length; i++)
                stack.push(info.children.objectAtIndex(i))
        }
    }
    return match
}

function run(argv) {
    const mode = argv.shift()
    const names = argv.map(normalized).filter(Boolean)
    if (!names.length || !["find", "press"].includes(mode)) throw Error("Etiket eksik")
    if (!$.AXIsProcessTrusted()) throw Error("Millow'a Erişilebilirlik izni verin")
    const processes = Application("System Events").applicationProcesses.whose({frontmost: true})()
    if (processes.length !== 1) throw Error("Öndeki uygulama bulunamadı")
    const pid = processes[0].unixId()
    const frontPid = () => $.NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier
    if (pid !== frontPid()) throw Error("Öndeki uygulama değişti")
    const app = $.AXUIElementCreateApplication(pid)
    $.AXUIElementSetMessagingTimeout(app, 0.5)
    const deadline = Date.now() + 3500
    const focusedWindow = () => read(app, "AXFocusedWindow") || read(app, "AXMainWindow")
    const window = focusedWindow()
    const match = find(window, ["AXButton"], names, deadline)
        || find(read(app, "AXMenuBar"), ["AXMenuItem", "AXMenuBarItem"], names, deadline)
    if (!match) return "missing"
    if (mode === "find") return "found"

    // Aynı referansı tekrar doğrula. Odak değişirse yeni pencereye veya
    // önceki uygulamaya tıklamak yerine işlemi iptal et.
    const latest = focusedWindow()
    if (window ? !latest || !$.CFEqual(window, latest) : latest)
        throw Error("Arama sırasında pencere değişti")
    const current = inspect(match.element)
    if (!current || !current.enabled || current.hidden || current.role !== match.role ||
        current.title !== match.title || frontPid() !== pid)
        throw Error("Arama sırasında hedef değişti")
    const status = $.AXUIElementPerformAction(match.element, $("AXPress"))
    if (status !== 0) throw Error("Öğeye basılamadı (" + status + ")")
    return "pressed"
}
