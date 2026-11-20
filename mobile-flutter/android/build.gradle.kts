allprojects {
    repositories {
        google()
        mavenCentral()
    }
}

val newBuildDir: Directory =
    rootProject.layout.buildDirectory
        .dir("../../build")
        .get()
rootProject.layout.buildDirectory.value(newBuildDir)

subprojects {
    val newSubprojectBuildDir: Directory = newBuildDir.dir(project.name)
    project.layout.buildDirectory.value(newSubprojectBuildDir)
}
subprojects {
    project.evaluationDependsOn(":app")
}

// 插件模块 Java/Kotlin JVM target 对齐（B4 引入 receive_sharing_intent 后暴露：
// 其 Kotlin=17 而 Java=1.8，Gradle 报 Inconsistent JVM Target Compatibility）。
// 用 plugins.withId 在插件_apply 时配置扩展（不用 afterEvaluate：evaluationDependsOn
// 会让部分模块先求值而抛 already evaluated；也不强制 realize 任务：会创建 unit-test
// 变体任务触发跨盘符相对路径错误）。AGP/KGP 类型来自 settings.gradle.kts 的 apply false 声明。
subprojects {
    plugins.withId("com.android.library") {
        extensions.configure<com.android.build.gradle.LibraryExtension>("android") {
            compileOptions {
                sourceCompatibility = JavaVersion.VERSION_17
                targetCompatibility = JavaVersion.VERSION_17
            }
        }
    }
    plugins.withId("org.jetbrains.kotlin.android") {
        extensions.configure<org.jetbrains.kotlin.gradle.dsl.KotlinAndroidProjectExtension>("kotlin") {
            compilerOptions {
                jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
            }
        }
    }
}

tasks.register<Delete>("clean") {
    delete(rootProject.layout.buildDirectory)
}
