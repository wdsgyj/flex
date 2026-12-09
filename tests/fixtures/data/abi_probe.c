/* Runs against the shipped, stripped dynamic library on each target. */
#include "flex_runtime.h"
#include <stdio.h>
#include <string.h>
#include <limits.h>
#define REQUIRE(x) do { if (!(x)) { fprintf(stderr,"data ABI failed at line %d\n",__LINE__); return 90; } } while (0)
static FlexSelect key(const char *s) {
    return (FlexSelect){.key=(const uint8_t *)s,.key_length=strlen(s),.mode=1};
}
static uint64_t escaped;
static uint32_t nested(uint64_t b, uint64_t user) {
    (void)user;
    FlexSelect k=key("text");
    const uint8_t value[]={0xE4,0xBD,0xA0,0xE5,0xA5,0xBD,0,0xF0,0x9F,0x98,0x80};
    return flex_builder_string(b,&k,value,sizeof value);
}
static uint32_t build(uint64_t b, uint64_t user) {
    (void)user; escaped=b;
    FlexSelect k=key("int");
    REQUIRE(flex_builder_int64(b,&k,INT64_MIN)==0);
    k=key("设置");
    REQUIRE(flex_builder_container(b,&k,6,nested,0)==0);
    k=key("numbers");
    const double numbers[]={-0.0,1.5,1e100};
    REQUIRE(flex_builder_float64_list(b,&k,numbers,3)==0);
    return 0;
}
static uint32_t duplicate(uint64_t b, uint64_t user) {
    (void)user;
    FlexSelect k=key("x");
    REQUIRE(flex_builder_null(b,&k)==0);
    REQUIRE(flex_builder_null(b,&k)==26);
    return 0;
}
int main(void) {
    REQUIRE(sizeof(FlexDataInfo)==72 && sizeof(FlexSelect)==32 && sizeof(FlexDataLimits)==32);
    uint8_t id[16]; REQUIRE(flex_runtime_info(id)==0);
    uint64_t root=0, copy=0, child=0, text=0;
    REQUIRE(flex_data_build(1,id,6,NULL,build,0,&root)==0);
    FlexSelect s=key("late"); REQUIRE(flex_builder_null(escaped,&s)==27);
    s=key("int"); int64_t n=0;
    REQUIRE(flex_data_int64(root,&s,&n)==0 && n==INT64_MIN);
    double d=9; REQUIRE(flex_data_float64(root,&s,&d)==22 && d==0);
    s=key("missing");n=9; REQUIRE(flex_data_int64(root,&s,&n)==23 && n==0);
    FlexDataInfo info; REQUIRE(flex_data_info(root,&info)==0);
    uint64_t owner=info.owner;
    REQUIRE(flex_data_import(1,id,info.bytes,info.byte_length,NULL,6,&copy)==0);
    s=key("设置"); REQUIRE(flex_data_child(copy,&s,6,&child)==0);
    s=key("text"); REQUIRE(flex_data_child(child,&s,4,&text)==0);
    REQUIRE(flex_data_release(copy)==0 && flex_data_release(child)==0);
    REQUIRE(flex_data_info(text,&info)==0 && info.owner!=owner && info.length==11);
    const uint8_t expected[]={0xE4,0xBD,0xA0,0xE5,0xA5,0xBD,0,0xF0,0x9F,0x98,0x80};
    REQUIRE(memcmp(info.bytes+info.offset,expected,sizeof expected)==0);
    REQUIRE(flex_data_release(text)==0);
    s=key("numbers"); REQUIRE(flex_data_child(root,&s,9,&child)==0);
    REQUIRE(flex_data_release(root)==0);
    s=(FlexSelect){.mode=2,.index=2};
    REQUIRE(flex_data_float64(child,&s,&d)==0 && d==1e100);
    flex_data_finalizer((void *)(uintptr_t)child);
    REQUIRE(flex_data_info(child,&info)==17 && info.bytes==NULL);
    root=99; REQUIRE(flex_data_build(1,id,6,NULL,duplicate,0,&root)==26 && root==0);
    REQUIRE(flex_data_import(1,id,(const uint8_t *)"bad",3,NULL,6,&root)==20 && root==0);
    puts("FLEX_DATA_ABI_PASS");
    return 0;
}
