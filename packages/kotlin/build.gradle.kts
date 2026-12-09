plugins {
    id("com.android.library") version "8.9.1"
    id("org.jetbrains.kotlin.android") version "2.1.0"
}

group = "dev.flex"

version = "1.0.0"

android {
    namespace = "dev.flex.runtime"
    compileSdk = 36
    defaultConfig {
        minSdk = 26
        ndk { abiFilters += "arm64-v8a" }
        consumerProguardFiles("consumer-rules.pro")
    }
    sourceSets["main"].jniLibs.srcDir("src/main/jniLibs")
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
}

// Public signatures expose CoroutineScope; consumers inherit the official coroutine API.
dependencies { api("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2") }
