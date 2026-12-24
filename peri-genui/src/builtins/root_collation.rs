//! GenUI 固定使用 ICU 根排序，避免相同程序的结果随宿主语言变化。

use icu_collator::provider::{self as collation, CollationReorderingV1, CollationTailoringV1};
use icu_collator::{options::CollatorOptions, Collator};
use icu_normalizer::provider as normalization;
use icu_provider::{DataError, DataErrorKind, DataMarker, DataProvider, DataRequest, DataResponse};

pub(super) fn collator() -> Result<Collator, DataError> {
    Collator::try_new_unstable(&RootData, Default::default(), CollatorOptions::default())
}

struct RootData;

// 仅转发根排序需要的标记，复用 ICU 自带的权重、元数据和规范分解表。
macro_rules! use_baked {
    ($provider:ident, $($marker:ident),+ $(,)?) => {
        $(
            impl DataProvider<$provider::$marker> for RootData {
                fn load(
                    &self,
                    req: DataRequest<'_>,
                ) -> Result<DataResponse<$provider::$marker>, DataError> {
                    DataProvider::<$provider::$marker>::load(&$provider::Baked, req)
                }
            }
        )+
    };
}

use_baked!(
    collation,
    CollationRootV1,
    CollationMetadataV1,
    CollationDiacriticsV1,
    CollationJamoV1,
    CollationSpecialPrimariesV1,
);
use_baked!(normalization, NormalizerNfdDataV1, NormalizerNfdTablesV1);

// ICU 构造器要求实现这两个接口，但根规则不会请求地区定制或脚本重排表。
// 若日后排序偏好变化，显式报错，避免静默切换排序语义。
impl DataProvider<CollationTailoringV1> for RootData {
    fn load(&self, req: DataRequest<'_>) -> Result<DataResponse<CollationTailoringV1>, DataError> {
        Err(DataErrorKind::MarkerNotFound.with_req(CollationTailoringV1::INFO, req))
    }
}

impl DataProvider<CollationReorderingV1> for RootData {
    fn load(&self, req: DataRequest<'_>) -> Result<DataResponse<CollationReorderingV1>, DataError> {
        Err(DataErrorKind::MarkerNotFound.with_req(CollationReorderingV1::INFO, req))
    }
}
