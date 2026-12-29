plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Written by android/build.sh: native libraries and generated Kotlin bindings
val rust = layout.buildDirectory.dir("rust").get().asFile

android {
    namespace = "lt.meshy.app"
    compileSdk = 35
    buildToolsVersion = "35.0.1"
    ndkVersion = "26.3.11579264"
    defaultConfig {
        applicationId = "lt.meshy.app"
        minSdk = 28
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
    }
    sourceSets["main"].apply {
        jniLibs.srcDir(rust.resolve("jniLibs"))
        java.srcDir(rust.resolve("kotlin"))
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    buildFeatures { buildConfig = true }
}

dependencies {
    // Used by the generated bindings to call into Rust
    implementation("net.java.dev.jna:jna:5.17.0@aar")
    testImplementation("junit:junit:4.13.2")
}

// The app has to work on phones without Google Play services. This also catches them when
// another library brings them in.
configurations.configureEach {
    resolutionStrategy.eachDependency {
        val forbidden = listOf("com.google.android.gms", "com.google.firebase", "com.google.android.play")
        if (forbidden.any { requested.group.startsWith(it) }) {
            throw GradleException("${requested.group}:${requested.name} needs Google Play services")
        }
    }
}
